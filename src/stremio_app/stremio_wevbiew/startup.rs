use native_windows_gui as nwg;
use std::{cell::RefCell, rc::Rc};
use webview2::{Controller, Error};
use winapi::{
    shared::{
        windef::HWND,
        winerror::{ERROR_INVALID_STATE, E_ABORT, HRESULT_FROM_WIN32},
    },
    um::winuser::IsWindow,
};

type Setup = Rc<RefCell<Option<Box<dyn FnOnce(Controller) -> webview2::Result<()>>>>>;

pub fn create_controller(
    hwnd: HWND,
    setup: impl FnOnce(Controller) -> webview2::Result<()> + 'static,
) {
    create_environment(hwnd, Rc::new(RefCell::new(Some(Box::new(setup)))), true);
}

fn create_environment(hwnd: HWND, setup: Setup, retry_available: bool) {
    let environment_setup = setup.clone();
    let result = webview2::EnvironmentBuilder::new()
        .with_additional_browser_arguments("--autoplay-policy=no-user-gesture-required --disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection")
        .build(move |environment| {
            match environment {
                Ok(environment) => {
                    let controller_setup = environment_setup.clone();
                    let result = environment.create_controller(hwnd, move |controller| {
                        match controller {
                            Ok(controller) => {
                                let setup = controller_setup.borrow_mut().take();
                                if let Some(setup) = setup {
                                    if let Err(error) = setup(controller) {
                                        report_error(hwnd, &error);
                                    }
                                }
                            }
                            Err(error) => failed(hwnd, controller_setup, error, retry_available),
                        }
                        // Never return an unhandled startup failure through the COM callback.
                        Ok(())
                    });
                    if let Err(error) = result {
                        failed(hwnd, environment_setup, error, retry_available);
                    }
                }
                Err(error) => failed(hwnd, environment_setup, error, retry_available),
            }
            Ok(())
        });
    if let Err(error) = result {
        failed(hwnd, setup, error, retry_available);
    }
}

fn should_retry(error: &Error, retry_available: bool) -> bool {
    retry_available
        && error.hresult() != HRESULT_FROM_WIN32(ERROR_INVALID_STATE)
        && error.hresult() != E_ABORT
}

fn failed(hwnd: HWND, setup: Setup, error: Error, retry_available: bool) {
    if setup.borrow().is_none() {
        return;
    }
    // Closing the parent cancels WebView creation. Do not recreate it or show a dialog.
    if unsafe { IsWindow(hwnd) } == 0 || error.hresult() == E_ABORT {
        setup.borrow_mut().take();
        return;
    }
    if should_retry(&error, retry_available) {
        eprintln!("WebView2 startup failed ({error}); retrying with a new environment");
        create_environment(hwnd, setup, false);
    } else {
        setup.borrow_mut().take();
        report_error(hwnd, &error);
    }
}

fn report_error(hwnd: HWND, error: &Error) {
    eprintln!("Cannot start WebView2: {error}");
    nwg::modal_error_message(
        nwg::ControlHandle::Hwnd(hwnd),
        "Cannot start Stremio",
        &format!("Stremio could not start Microsoft Edge WebView2.\n\n{error}\n\nPlease restart Stremio. If the problem persists, repair or reinstall the Microsoft Edge WebView2 Runtime."),
    );
    // modal_fatal_message panics, which aborts when called inside a WebView2 callback.
    nwg::stop_thread_dispatch();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnected_controller_gets_one_retry() {
        let error = Error::new(0x80010108_u32 as i32); // RPC_E_DISCONNECTED
        assert!(should_retry(&error, true));
        assert!(!should_retry(&error, false));
    }

    #[test]
    fn mismatched_environment_options_are_not_retried() {
        let error = Error::new(HRESULT_FROM_WIN32(ERROR_INVALID_STATE));
        assert!(!should_retry(&error, true));
    }

    #[test]
    fn cancelled_creation_is_not_retried() {
        assert!(!should_retry(&Error::new(E_ABORT), true));
    }
}
