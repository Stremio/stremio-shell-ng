use std::{cell::Cell, rc::Rc};

use serde::Deserialize;
use winapi::shared::windef::HWND;
use windows::{
    core::{factory, Result, HSTRING},
    Foundation::{TypedEventHandler, Uri},
    Media::{
        MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControls,
        SystemMediaTransportControlsButton, SystemMediaTransportControlsButtonPressedEventArgs,
    },
    Storage::Streams::RandomAccessStreamReference,
    Win32::{Foundation, System::WinRT::ISystemMediaTransportControlsInterop},
};

use crate::stremio_app::ipc::RPCResponse;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaStatus {
    paused: bool,
    can_go_next: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaMetadata {
    title: String,
    artist: Option<String>,
    art_url: Option<String>,
}

pub enum MediaEvent {
    Status(MediaStatus),
    Metadata(MediaMetadata),
    Idle(bool),
}

pub struct MediaControls {
    controls: SystemMediaTransportControls,
    button_pressed: i64,
    events: flume::Receiver<MediaEvent>,
    active: Rc<Cell<bool>>,
    idle: Cell<bool>,
    paused: Cell<bool>,
}

impl MediaControls {
    pub fn new(
        hwnd: HWND,
        events: flume::Receiver<MediaEvent>,
        web_tx: flume::Sender<String>,
        active: Rc<Cell<bool>>,
    ) -> Result<Self> {
        let interop =
            factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()?;
        let controls: SystemMediaTransportControls =
            unsafe { interop.GetForWindow(Foundation::HWND(hwnd.cast())) }?;
        controls.SetIsEnabled(false)?;
        controls.SetIsPlayEnabled(true)?;
        controls.SetIsPauseEnabled(true)?;
        controls.SetIsNextEnabled(true)?;
        controls.SetIsPreviousEnabled(false)?;
        controls.SetIsStopEnabled(false)?;
        let button_pressed = controls.ButtonPressed(&TypedEventHandler::<
            _,
            SystemMediaTransportControlsButtonPressedEventArgs,
        >::new(move |_, args| {
            let action = match args.ok()?.Button()? {
                SystemMediaTransportControlsButton::Play => "play",
                SystemMediaTransportControlsButton::Pause => "pause",
                SystemMediaTransportControlsButton::Next => "next-track",
                _ => return Ok(()),
            };
            web_tx.send(RPCResponse::media_key(action)).ok();
            Ok(())
        }))?;
        Ok(Self {
            controls,
            button_pressed,
            events,
            active,
            idle: Cell::new(true),
            paused: Cell::new(true),
        })
    }

    pub fn process_events(&self) {
        for event in self.events.try_iter() {
            let result = match event {
                MediaEvent::Status(status) => self.set_status(status),
                MediaEvent::Metadata(metadata) => self.set_metadata(metadata),
                MediaEvent::Idle(idle) => {
                    self.idle.set(idle);
                    self.update()
                }
            };
            if let Err(error) = result {
                eprintln!("Cannot update the media controls: {error}");
            }
        }
    }

    fn set_status(&self, status: MediaStatus) -> Result<()> {
        self.paused.set(status.paused);
        self.controls
            .SetIsNextEnabled(status.can_go_next.unwrap_or(true))?;
        self.update()
    }

    fn set_metadata(&self, metadata: MediaMetadata) -> Result<()> {
        let updater = self.controls.DisplayUpdater()?;
        updater.ClearAll()?;
        updater.SetType(MediaPlaybackType::Video)?;
        let video = updater.VideoProperties()?;
        video.SetTitle(&HSTRING::from(metadata.title))?;
        video.SetSubtitle(&HSTRING::from(metadata.artist.unwrap_or_default()))?;
        if let Some(thumbnail) = metadata.art_url.and_then(|url| {
            Uri::CreateUri(&HSTRING::from(url))
                .and_then(|uri| RandomAccessStreamReference::CreateFromUri(&uri))
                .ok()
        }) {
            updater.SetThumbnail(&thumbnail)?;
        }
        updater.Update()
    }

    fn update(&self) -> Result<()> {
        if self.idle.get() {
            return self.close();
        }
        if self.paused.get() && !self.active.get() {
            return Ok(());
        }
        self.controls.SetPlaybackStatus(if self.paused.get() {
            MediaPlaybackStatus::Paused
        } else {
            MediaPlaybackStatus::Playing
        })?;
        self.controls.SetIsEnabled(true)?;
        self.active.set(true);
        Ok(())
    }

    fn close(&self) -> Result<()> {
        self.active.set(false);
        self.controls
            .SetPlaybackStatus(MediaPlaybackStatus::Closed)?;
        self.controls.SetIsEnabled(false)?;
        let updater = self.controls.DisplayUpdater()?;
        updater.ClearAll()?;
        updater.Update()
    }
}

impl Drop for MediaControls {
    fn drop(&mut self) {
        self.controls.RemoveButtonPressed(self.button_pressed).ok();
        self.close().ok();
    }
}
