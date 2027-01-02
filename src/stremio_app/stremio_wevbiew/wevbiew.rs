use crate::stremio_app::constants::{safe_url, SERVER_IPC_KEY};
use crate::stremio_app::ipc;
use native_windows_gui::{self as nwg, PartialUi};
use once_cell::unsync::OnceCell;
use serde_json::json;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::mem;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;
use urlencoding::decode;
use webview2::{check_hresult, Controller, WebErrorStatus};
use webview2_sys::ICoreWebView2Settings3;
use winapi::shared::windef::HWND;
use winapi::um::winuser::{
    GetActiveWindow, GetClientRect, GetKeyState, IsWindowVisible, VK_CONTROL, VK_F7, VK_LEFT,
    VK_RIGHT, WM_APPCOMMAND, WM_SETFOCUS, WM_WINDOWPOSCHANGED,
};

const SEEK_KEY_REPEAT_INTERVAL_MS: u128 = 150;
const APPCOMMAND_MEDIA_NEXTTRACK: u32 = 11;
const APPCOMMAND_MEDIA_PREVIOUSTRACK: u32 = 12;
const APPCOMMAND_MEDIA_PLAY_PAUSE: u32 = 14;
const APPCOMMAND_MEDIA_PLAY: u32 = 46;
const APPCOMMAND_MEDIA_PAUSE: u32 = 47;
const VK_F: u32 = b'F' as u32;

#[derive(Default)]
pub struct WebView {
    endpoint: Rc<RefCell<Option<String>>>,
    pub dev_tools: Rc<OnceCell<bool>>,
    pub controller: Rc<OnceCell<Controller>>,
    pub channel: ipc::Channel,
    notice: nwg::Notice,
    compute: RefCell<Option<thread::JoinHandle<()>>>,
    message_queue: Arc<Mutex<VecDeque<String>>>,
}

impl WebView {
    pub fn navigate(&self, endpoint: String) -> webview2::Result<()> {
        *self.endpoint.borrow_mut() = Some(endpoint.clone());
        if let Some(controller) = self.controller.get() {
            Self::navigate_webview(&controller.get_webview()?, &endpoint)?;
        }
        Ok(())
    }

    pub fn retry(&self) -> webview2::Result<()> {
        if let (Some(controller), Some(endpoint)) =
            (self.controller.get(), self.endpoint.borrow().as_deref())
        {
            let webview = controller.get_webview()?;
            if webview.get_source()? == endpoint {
                webview.reload()?;
            } else {
                webview.navigate(endpoint)?;
            }
        }
        Ok(())
    }

    fn navigate_webview(webview: &webview2::WebView, endpoint: &str) -> webview2::Result<()> {
        let source = webview.get_source()?;
        if source.split('#').next() == endpoint.split('#').next() {
            // A fragment-only navigation would leave Core connected to the failed server.
            // Set the new endpoint before reloading, including when the port is unchanged.
            let fragment = endpoint.split_once('#').map(|(_, hash)| hash).unwrap_or("");
            webview.execute_script(
                &format!(
                    "window.location.hash = {}; window.location.reload();",
                    json!(fragment)
                ),
                |_| Ok(()),
            )
        } else {
            webview.navigate(endpoint)
        }
    }

    pub fn set_interface_scale(&self, scale: u64) {
        if let Some(controller) = self.controller.get() {
            if let Err(error) = controller.put_zoom_factor(scale as f64 / 100.0) {
                eprintln!("Cannot set interface scale: {error}");
            }
        }
    }

    pub fn fit_to_window(&self, hwnd: Option<HWND>) {
        if let Some(hwnd) = hwnd {
            unsafe {
                let mut rect = mem::zeroed();
                GetClientRect(hwnd, &mut rect);
                self.controller
                    .get()
                    .and_then(|controller| controller.put_bounds(rect).ok());
            }
        }
    }

    // Without this the web UI keeps rendering at full speed while the window is in the tray.
    fn sync_visibility(controller: &Controller, hwnd: HWND) {
        let visible = unsafe { IsWindowVisible(hwnd) != 0 };
        if controller.get_is_visible().ok() == Some(visible) {
            return;
        }
        controller.put_is_visible(visible).ok();
        // The web UI can't take the focus while it's hidden, so it has to get it now.
        if visible && unsafe { GetActiveWindow() } == hwnd {
            controller
                .move_focus(webview2::MoveFocusReason::Programmatic)
                .ok();
        }
    }

    fn resize_to_window_bounds(controller: Option<&Controller>, hwnd: Option<HWND>) {
        if let (Some(controller), Some(hwnd)) = (controller, hwnd) {
            unsafe {
                let mut rect = mem::zeroed();
                GetClientRect(hwnd, &mut rect);
                controller.put_bounds(rect).ok();
            }
        }
    }
}

impl PartialUi for WebView {
    fn build_partial<W: Into<nwg::ControlHandle>>(
        data: &mut Self,
        parent: Option<W>,
    ) -> Result<(), nwg::NwgError> {
        println!("Building WebView");
        let (tx, rx) = flume::unbounded();
        let tx_drag_drop = tx.clone();
        let tx_media = tx.clone();
        let (tx_web, rx_web) = flume::unbounded();
        let tx_fs = tx_web.clone();
        data.channel = RefCell::new(Some((tx, rx_web)));

        let parent = parent.expect("No parent window").into();

        let hwnd = parent.hwnd().expect("Cannot obtain window handle");
        nwg::Notice::builder()
            .parent(parent)
            .build(&mut data.notice)
            .ok();
        let controller_clone = data.controller.clone();
        let endpoint = data.endpoint.clone();
        let webview_flags = "--autoplay-policy=no-user-gesture-required --disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection";
        let result = webview2::EnvironmentBuilder::new()
            .with_additional_browser_arguments(webview_flags)
            .build(move |env| {
                env.expect("Cannot obtain webview environment")
                    .create_controller(hwnd, move |controller| {
                        let controller = controller.expect("Cannot obtain webview controller");
                        if let Ok(controller2) = controller.get_controller2() {
                            controller2
                                .put_default_background_color(webview2_sys::Color {
                                    r: 255,
                                    g: 255,
                                    b: 255,
                                    a: 0,
                                })
                                .ok();
                        } else {
                            eprintln!("failed to get interface to controller2");
                        }
                    let webview = controller
                            .get_webview()
                            .expect("Cannot obtain webview from controller");
                    let settings = webview.get_settings().unwrap();
                    settings.put_is_status_bar_enabled(false).ok();
                    settings.put_are_dev_tools_enabled(true).ok();
                    settings.put_are_default_context_menus_enabled(true).ok();
                    // Web handles zoom shortcuts so they update the saved interface scale.
                    settings.put_is_zoom_control_enabled(false).ok();
                    settings.put_is_built_in_error_page_enabled(false).ok();
                    settings.put_are_host_objects_allowed(false).ok();
                    settings.put_are_default_script_dialogs_enabled(false).ok();
                    if let Some(settings3) = settings
                        .as_inner()
                        .get_interface::<dyn ICoreWebView2Settings3>()
                    {
                        check_hresult(unsafe {
                            settings3.put_are_browser_accelerator_keys_enabled(0)
                        })
                        .ok();
                    }

                    // Handle window.open and href
                    webview.add_new_window_requested(move |_webview, event| {
                        if let Ok(uri) = event.get_uri() {
                            if let Some(final_url) = safe_url(&uri) {
                                if let Err(e) = open::that(final_url) {
                                    eprintln!("Failed to open URL: {e}");
                                }
                            }
                        }

                        Ok(())
                    })?;

                    let navigation_endpoint = endpoint.clone();
                    webview.add_navigation_starting(move |_webview, event| {
                        let uri = event.get_uri()?;
                        if !same_origin(&trusted_origin(&navigation_endpoint), &uri) {
                            event.put_cancel(true)?;
                            if let Some(final_url) = safe_url(&uri) {
                                if let Err(e) = open::that(final_url) {
                                    eprintln!("Failed to open URL: {e}");
                                }
                            }
                        }
                        Ok(())
                    })?;

                    let load_error_tx = tx_web.clone();
                    webview.add_navigation_completed(move |_webview, event| {
                        if !event.get_is_success()? {
                            let status = event.get_web_error_status()?;
                            if status != WebErrorStatus::OperationCanceled {
                                load_error_tx.send(ipc::RPCResponse::response_message(Some(json!(["app-load-error", format!("{status:?}")])))).ok();
                            }
                        }
                        Ok(())
                    })?;

                    let navigation_tx = tx_web.clone();
                    let message_endpoint = endpoint.clone();
                        webview.add_web_message_received(move |_w, msg| {
                            let source = msg.get_source()?;
                            if !same_origin(&trusted_origin(&message_endpoint), &source) {
                                eprintln!("Ignored web message from {source}");
                                return Ok(());
                            }
                            let msg = msg.try_get_web_message_as_string()?;
                            tx_web.send(msg).ok();
                            Ok(())
                        }).expect("Cannot add web message received");
                        webview.add_new_window_requested(move |_w, msg| {
                            if let Some(file) = msg.get_uri().ok().and_then(|str| {decode(str.as_str()).ok().map(Cow::into_owned)}) {
                                tx_drag_drop.send(ipc::RPCResponse::response_message(Some(json!(["dragdrop" ,[file]])))).ok();
                                msg.put_handled(true).ok();
                            }
                            Ok(())
                        }).expect("Cannot add D&D handler");
                        webview.add_contains_full_screen_element_changed(move |wv| {
                            if let Ok(visibility) = wv.get_contains_full_screen_element() {
                                tx_fs.send(ipc::RPCResponse::response_message(Some(json!(["win-set-visibility" , {"fullscreen": visibility}])))).ok();
                            }
                            Ok(())
                        }).expect("Cannot add full screen element changed");

                        webview.add_content_loading(move |wv, _| {
                            wv.execute_script(format!(
                                    "window.stremio_server_ipc_key='{}'",
                                    std::env::var(SERVER_IPC_KEY).unwrap_or_default()
                            ).as_str(), |_| Ok(())
                            ).expect("Cannot add SERVER_IPC_KEY to webview");

                            wv.execute_script(r##"
                            window.addEventListener('contextmenu', event => {
                                if (event.shiftKey) event.stopImmediatePropagation();
                            }, true);
                            window.addEventListener('mouseup', event => {
                                if (event.shiftKey && event.button === 2) {
                                    event.stopImmediatePropagation();
                                }
                            }, true);
                            try{console.log('Shell JS injected');if(window.self === window.top) {
                                window.qt={webChannelTransport:{send:window.chrome.webview.postMessage}};
                                window.chrome.webview.addEventListener('message',ev=>window.qt.webChannelTransport.onmessage(ev));
                                document.addEventListener('click', event => {
                                    const link = event.target.closest('a[href]');
                                    const href = link && link.getAttribute('href');
                                    if (href && (href.startsWith('data:application/octet-stream;charset=utf-8;base64,') || /^vlc:/i.test(href))) {
                                        event.preventDefault();
                                        window.chrome.webview.postMessage(JSON.stringify({id: 1, args: ['play-external', href]}));
                                    }
                                }, true);
                                }}catch(e){}
                            window.addEventListener("load", function() {if(initShellComm) try { initShellComm() } catch(e) {}}, false)

                            "##, |_| Ok(())).expect("Cannot add script to webview");
                            Ok(())
                        }).expect("Cannot add content loading");

                        WebView::resize_to_window_bounds(Some(&controller), Some(hwnd));
                        WebView::sync_visibility(&controller, hwnd);
                        controller
                            .move_focus(webview2::MoveFocusReason::Programmatic)
                            .ok();
                        let last_seek_repeat: RefCell<HashMap<u32, Instant>> =
                            RefCell::new(HashMap::new());
                        controller.add_accelerator_key_pressed(move |_, e| {
                            let k = e.get_virtual_key()?;
                            let ctrl_pressed =
                                unsafe { (GetKeyState(VK_CONTROL) as u16 & 0x8000) != 0 };
                            if k == VK_F7 as u32 || (k == VK_F && ctrl_pressed) {
                                return e.put_handled(true);
                            }

                            if k != VK_LEFT as u32 && k != VK_RIGHT as u32 {
                                return Ok(());
                            }

                            let status = e.get_physical_key_status()?;
                            if status.is_key_released != 0 {
                                last_seek_repeat.borrow_mut().remove(&k);
                                return Ok(());
                            }

                            if status.was_key_down != 0 {
                                let now = Instant::now();
                                let mut repeats = last_seek_repeat.borrow_mut();
                                if let Some(last) = repeats.get(&k) {
                                    if now.duration_since(*last).as_millis()
                                        < SEEK_KEY_REPEAT_INTERVAL_MS
                                    {
                                        return e.put_handled(true);
                                    }
                                }
                                repeats.insert(k, now);
                            }

                            Ok(())
                        })
                        .unwrap();

                        let navigation = endpoint.borrow().clone();
                        controller_clone
                            .set(controller)
                            .expect("Cannot update the controller");
                        if let Some(endpoint) = navigation {
                            if WebView::navigate_webview(&webview, &endpoint).is_err() {
                                navigation_tx.send(ipc::RPCResponse::response_message(Some(json!(["app-error", format!("Cannot load WEB UI at '{}'", &endpoint)])))).ok();
                            }
                        }
                        Ok(())
                    })
            });
        if let Err(e) = result {
            nwg::modal_fatal_message(
                parent,
                "Failed to Create WebView2 Environment",
                &format!("{e}"),
            );
        }

        let sender = data.notice.sender();
        let message = data.message_queue.clone();
        *data.compute.borrow_mut() = Some(thread::spawn(move || loop {
            if let Ok(msg) = rx.recv() {
                let mut message = message.lock().unwrap();
                message.push_back(msg);
                sender.notice();
            }
        }));

        // handler ids equal or smaller than 0xFFFF are reserved by NWG
        let handler_id = 0x10000;
        let controller_clone = data.controller.clone();
        nwg::bind_raw_event_handler(&parent, handler_id, move |hwnd, msg, _w, l| {
            if msg == WM_WINDOWPOSCHANGED {
                if let Some(controller) = controller_clone.get() {
                    WebView::sync_visibility(controller, hwnd);
                }
            } else if msg == WM_SETFOCUS {
                controller_clone.get().and_then(|controller| {
                    controller
                        .move_focus(webview2::MoveFocusReason::Programmatic)
                        .ok()
                });
            } else if msg == WM_APPCOMMAND {
                let cmd = ((l >> 16) & 0xFFF) as u32;
                let action = match cmd {
                    APPCOMMAND_MEDIA_PLAY_PAUSE
                    | APPCOMMAND_MEDIA_PLAY
                    | APPCOMMAND_MEDIA_PAUSE => Some("play-pause"),
                    APPCOMMAND_MEDIA_NEXTTRACK => Some("next-track"),
                    APPCOMMAND_MEDIA_PREVIOUSTRACK => Some("previous-track"),
                    _ => None,
                };
                if let Some(action) = action {
                    tx_media.send(ipc::RPCResponse::media_key(action)).ok();
                    return Some(1);
                }
            }
            None
        })
        .ok();

        Ok(())
    }
    fn process_event<'a>(
        &self,
        evt: nwg::Event,
        _evt_data: &nwg::EventData,
        handle: nwg::ControlHandle,
    ) {
        use nwg::Event as E;
        if evt == E::OnNotice && handle == self.notice.handle {
            let message_queue = self.message_queue.clone();
            if let Some(controller) = self.controller.get() {
                let webview = controller.get_webview().expect("Cannot get vebview");
                let mut message_queue = message_queue.lock().unwrap();
                for msg in message_queue.drain(..) {
                    webview.post_web_message_as_string(msg.as_str()).ok();
                }
            }
        }
    }
}

fn trusted_origin(endpoint: &RefCell<Option<String>>) -> Option<url::Origin> {
    endpoint
        .borrow()
        .as_deref()
        .and_then(|endpoint| url::Url::parse(endpoint).ok())
        .map(|endpoint| endpoint.origin())
}

fn same_origin(trusted: &Option<url::Origin>, uri: &str) -> bool {
    match trusted {
        Some(trusted) => url::Url::parse(uri).is_ok_and(|url| url.origin() == *trusted),
        None => false,
    }
}
