use std::{
    ptr,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use winapi::{
    shared::{winerror::SUCCEEDED, wtypes::VT_LPWSTR},
    um::{
        combaseapi::{CoCreateInstance, CoInitializeEx, PropVariantClear, CLSCTX_ALL},
        coml2api::STGM_READ,
        functiondiscoverykeys_devpkey::PKEY_Device_FriendlyName,
        mmdeviceapi::{
            eMultimedia, eRender, CLSID_MMDeviceEnumerator, IMMDevice, IMMDeviceEnumerator,
        },
        objbase::COINIT_MULTITHREADED,
        propidl::PROPVARIANT,
        propsys::IPropertyStore,
    },
    Interface,
};

use crate::stremio_app::ipc::RPCResponse;

const POLL_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone)]
pub struct AudioOutput {
    current: Arc<Mutex<Option<String>>>,
    web_tx: flume::Sender<String>,
}

impl AudioOutput {
    pub fn new(web_tx: flume::Sender<String>, mpv_device: Option<String>) -> Self {
        let current = Arc::new(Mutex::new(None));
        let output = Self { current, web_tx };
        let watcher = output.clone();
        thread::spawn(move || {
            if !SUCCEEDED(unsafe { CoInitializeEx(ptr::null_mut(), COINIT_MULTITHREADED) }) {
                eprintln!("Cannot initialize COM for the audio output watcher");
                return;
            }
            let mut enumerator: *mut IMMDeviceEnumerator = ptr::null_mut();
            loop {
                if enumerator.is_null() {
                    enumerator = create_enumerator();
                }
                let name = match mpv_device.as_deref() {
                    None | Some("auto") => default_output_name(enumerator),
                    Some(device) => match device.strip_prefix("wasapi/") {
                        Some(id) => output_name(enumerator, id),
                        None => Some(device.to_owned()),
                    },
                };
                if name.is_none() && !enumerator.is_null() {
                    unsafe { (*enumerator).Release() };
                    enumerator = ptr::null_mut();
                }
                let changed = {
                    let mut current = watcher.current.lock().unwrap();
                    let changed = *current != name;
                    *current = name;
                    changed
                };
                if changed {
                    watcher.send();
                }
                thread::sleep(POLL_INTERVAL);
            }
        });
        output
    }

    pub fn send(&self) {
        let name = self.current.lock().unwrap().clone();
        self.web_tx
            .send(RPCResponse::audio_output_changed(name.as_deref()))
            .ok();
    }
}

fn create_enumerator() -> *mut IMMDeviceEnumerator {
    let mut enumerator: *mut IMMDeviceEnumerator = ptr::null_mut();
    let created = SUCCEEDED(unsafe {
        CoCreateInstance(
            &CLSID_MMDeviceEnumerator,
            ptr::null_mut(),
            CLSCTX_ALL,
            &IMMDeviceEnumerator::uuidof(),
            &mut enumerator as *mut _ as *mut _,
        )
    });
    if created {
        enumerator
    } else {
        ptr::null_mut()
    }
}

fn default_output_name(enumerator: *mut IMMDeviceEnumerator) -> Option<String> {
    if enumerator.is_null() {
        return None;
    }
    let mut device: *mut IMMDevice = ptr::null_mut();
    if !SUCCEEDED(unsafe {
        (*enumerator).GetDefaultAudioEndpoint(eRender, eMultimedia, &mut device)
    }) {
        return None;
    }
    friendly_name(device)
}

fn output_name(enumerator: *mut IMMDeviceEnumerator, id: &str) -> Option<String> {
    if enumerator.is_null() {
        return None;
    }
    let id: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
    let mut device: *mut IMMDevice = ptr::null_mut();
    if !SUCCEEDED(unsafe { (*enumerator).GetDevice(id.as_ptr(), &mut device) }) {
        return None;
    }
    friendly_name(device)
}

fn friendly_name(device: *mut IMMDevice) -> Option<String> {
    unsafe {
        let mut store: *mut IPropertyStore = ptr::null_mut();
        let opened = SUCCEEDED((*device).OpenPropertyStore(STGM_READ, &mut store));
        (*device).Release();
        if !opened {
            return None;
        }

        let mut value: PROPVARIANT = std::mem::zeroed();
        let mut name = None;
        if SUCCEEDED((*store).GetValue(&PKEY_Device_FriendlyName, &mut value)) {
            if value.vt as u32 == VT_LPWSTR {
                let text = *value.data.pwszVal();
                if !text.is_null() {
                    let len = (0..).take_while(|&i| *text.add(i) != 0).count();
                    name = Some(String::from_utf16_lossy(std::slice::from_raw_parts(
                        text, len,
                    )));
                }
            }
            PropVariantClear(&mut value);
        }
        (*store).Release();
        name
    }
}
