use crate::stremio_app::constants::{WINDOW_MIN_HEIGHT, WINDOW_MIN_WIDTH};
use anyhow::Context;
use libmpv2::Mpv;
use native_windows_derive::NwgPartial;
use native_windows_gui as nwg;
use std::{
    cell::RefCell,
    env,
    sync::mpsc::{self, Sender},
    thread,
};
use winapi::um::winuser::{
    GetWindowLongW, SetWindowLongW, GWL_STYLE, SS_TYPEMASK, WS_CLIPCHILDREN,
};

#[derive(Default, NwgPartial)]
pub struct SplashVideo {
    playing: RefCell<Option<Sender<()>>>,
    #[nwg_layout(margin: [0, 0, 0, 0], spacing: 0, min_size: [WINDOW_MIN_WIDTH as u32, WINDOW_MIN_HEIGHT as u32])]
    grid: nwg::GridLayout,
    #[nwg_control(background_color: Some([0, 0, 0]))]
    #[nwg_layout_item(layout: grid, col: 0, row: 0)]
    frame: nwg::ImageFrame,
}

impl SplashVideo {
    pub fn visible(&self) -> bool {
        self.frame.visible()
    }
    pub fn hide(&self) {
        self.frame.set_visible(false);
        self.playing.take();
    }
    pub fn show(&self) {
        self.frame.set_visible(true);
        let Some(hwnd) = self.frame.handle.hwnd() else {
            return;
        };
        // A bitmap control without a bitmap is never painted; a text one is filled with the background.
        unsafe {
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            SetWindowLongW(
                hwnd,
                GWL_STYLE,
                (style & !SS_TYPEMASK | WS_CLIPCHILDREN) as i32,
            );
        }
        let window = hwnd as i64;
        let (sender, stopped) = mpsc::channel();
        thread::spawn(move || match play(window) {
            Ok(_mpv) => {
                stopped.recv().ok();
            }
            Err(error) => eprintln!("Cannot play the splash video: {error:#}"),
        });
        *self.playing.borrow_mut() = Some(sender);
    }
}

fn play(window: i64) -> anyhow::Result<Mpv> {
    let path = env::current_exe()?.with_file_name("splash.mp4");
    let path = path.to_str().context("the path is not valid Unicode")?;
    let mpv = Mpv::with_initializer(|options| {
        options.set_property("wid", window)?;
        options.set_property("keep-open", "yes")
    })?;
    mpv.command("loadfile", &[path])?;
    Ok(mpv)
}
