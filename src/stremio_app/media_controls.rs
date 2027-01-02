use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use serde::Deserialize;
use url::{Host, Url};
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
    can_go_next: Cell<bool>,
    metadata: RefCell<Option<MediaMetadata>>,
    processing: Cell<bool>,
}

struct ProcessingGuard<'a>(&'a Cell<bool>);

impl Drop for ProcessingGuard<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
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
            can_go_next: Cell::new(true),
            metadata: RefCell::new(None),
            processing: Cell::new(false),
        })
    }

    pub fn process_events(&self) {
        if self.processing.replace(true) {
            return;
        }
        let _guard = ProcessingGuard(&self.processing);
        while let Ok(event) = self.events.try_recv() {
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
        self.can_go_next.set(status.can_go_next.unwrap_or(true));
        self.update()
    }

    fn set_metadata(&self, metadata: MediaMetadata) -> Result<()> {
        *self.metadata.borrow_mut() = Some(metadata);
        if self.active.get() {
            self.show_metadata()
        } else {
            Ok(())
        }
    }

    fn show_metadata(&self) -> Result<()> {
        let metadata = self.metadata.borrow();
        let Some(metadata) = metadata.as_ref() else {
            return Ok(());
        };
        let updater = self.controls.DisplayUpdater()?;
        updater.ClearAll()?;
        updater.SetType(MediaPlaybackType::Video)?;
        let video = updater.VideoProperties()?;
        video.SetTitle(&HSTRING::from(&metadata.title))?;
        video.SetSubtitle(&HSTRING::from(
            metadata.artist.as_deref().unwrap_or_default(),
        ))?;
        if let Some(url) = metadata.art_url.as_deref().and_then(thumbnail_url) {
            let result = Uri::CreateUri(&HSTRING::from(url.as_str()))
                .and_then(|uri| RandomAccessStreamReference::CreateFromUri(&uri))
                .and_then(|thumbnail| updater.SetThumbnail(&thumbnail));
            if let Err(error) = result {
                eprintln!("Cannot set the media thumbnail: {error}");
            }
        }
        updater.Update()
    }

    fn update(&self) -> Result<()> {
        if self.idle.get() {
            return self.close();
        }
        let was_active = self.active.get();
        if self.paused.get() && !was_active {
            return Ok(());
        }
        self.controls.SetIsNextEnabled(self.can_go_next.get())?;
        self.controls.SetPlaybackStatus(if self.paused.get() {
            MediaPlaybackStatus::Paused
        } else {
            MediaPlaybackStatus::Playing
        })?;
        self.controls.SetIsEnabled(true)?;
        self.active.set(true);
        if was_active {
            Ok(())
        } else {
            self.show_metadata()
        }
    }

    fn close(&self) -> Result<()> {
        self.paused.set(true);
        if !self.active.get() {
            return Ok(());
        }
        self.metadata.take();
        let closed = self.controls.SetPlaybackStatus(MediaPlaybackStatus::Closed);
        self.controls.SetIsEnabled(false)?;
        self.active.set(false);
        let updater = self.controls.DisplayUpdater()?;
        updater.ClearAll()?;
        updater.Update()?;
        closed
    }
}

impl Drop for MediaControls {
    fn drop(&mut self) {
        self.controls.RemoveButtonPressed(self.button_pressed).ok();
        self.close().ok();
    }
}

fn thumbnail_url(input: &str) -> Option<Url> {
    let url = Url::parse(input).ok()?;
    let allowed = matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && is_public_host(&url.host()?);
    allowed.then_some(url)
}

fn is_public_host(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(domain) => {
            domain
                .trim_end_matches('.')
                .rsplit_once('.')
                .is_some_and(|(_, suffix)| {
                    !matches!(suffix, "localhost" | "local" | "internal" | "lan")
                })
        }
        Host::Ipv4(ip) => {
            let [first, second, ..] = ip.octets();
            !(first == 0
                || first >= 224
                || (first == 100 && (64..128).contains(&second))
                || ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local())
        }
        Host::Ipv6(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::thumbnail_url;

    #[test]
    fn public_web_thumbnails_are_allowed() {
        for url in [
            "https://images.metahub.space/logo/medium/tt1254207/img",
            "http://example.com/logo.png?size=large",
            "http://example.com:7000/logo.png",
            "http://93.184.215.14:7000/logo.png",
        ] {
            assert_eq!(thumbnail_url(url).unwrap().as_str(), url);
        }
    }

    #[test]
    fn non_web_thumbnails_are_rejected() {
        for url in [
            "",
            "logo.png",
            "//server/share/logo.png",
            r"\\server\share\logo.png",
            r"C:\Users\Test\logo.png",
            "file:///C:/Users/Test/logo.png",
            "file://server/share/logo.png",
            "ms-appx:///logo.png",
            "ms-appdata:///local/logo.png",
            "data:image/png;base64,AAAA",
            "ftp://example.com/logo.png",
        ] {
            assert_eq!(thumbnail_url(url), None, "{url}");
        }
    }

    #[test]
    fn thumbnails_with_credentials_are_rejected() {
        for url in [
            "https://user@example.com/logo.png",
            "https://user:password@example.com/logo.png",
            "https://:password@example.com/logo.png",
        ] {
            assert_eq!(thumbnail_url(url), None, "{url}");
        }
    }

    #[test]
    fn local_network_thumbnails_are_rejected() {
        for url in [
            "http://intranet/logo.png",
            "https://intranet./logo.png",
            "http://localhost:11470/logo.png",
            "http://LOCALHOST./logo.png",
            "http://addon.localhost/logo.png",
            "http://nas.local/logo.png",
            "http://127.0.0.1:11470/logo.png",
            "http://127.1/logo.png",
            "http://2130706433/logo.png",
            "http://0.0.0.0/logo.png",
            "http://10.0.0.1/logo.png",
            "http://100.64.0.1/logo.png",
            "http://169.254.169.254/logo.png",
            "http://172.16.0.1/logo.png",
            "https://192.168.1.1/logo.png",
            "http://255.255.255.255/logo.png",
            "http://[::1]/logo.png",
            "http://[::ffff:127.0.0.1]/logo.png",
            "http://[fe80::1]/logo.png",
        ] {
            assert_eq!(thumbnail_url(url), None, "{url}");
        }
    }
}
