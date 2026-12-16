use std::{
    ptr,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use winapi::{
    shared::{winerror::SUCCEEDED, wtypes::VT_LPWSTR},
    um::{
        combaseapi::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, PropVariantClear, CLSCTX_ALL,
        },
        coml2api::STGM_READ,
        functiondiscoverykeys_devpkey::PKEY_Device_FriendlyName,
        mmdeviceapi::{
            eMultimedia, eRender, CLSID_MMDeviceEnumerator, IMMDevice, IMMDeviceCollection,
            IMMDeviceEnumerator, DEVICE_STATE_ACTIVE,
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
            let selector = match parse_device(mpv_device.as_deref()) {
                Device::Default => None,
                Device::Wasapi(selector) => Some(selector),
                Device::Other(name) => {
                    *watcher.current.lock().unwrap() = Some(name.to_owned());
                    watcher.send();
                    return;
                }
            };
            if !SUCCEEDED(unsafe { CoInitializeEx(ptr::null_mut(), COINIT_MULTITHREADED) }) {
                eprintln!("Cannot initialize COM for the audio output watcher");
                return;
            }
            let mut enumerator: *mut IMMDeviceEnumerator = ptr::null_mut();
            loop {
                if enumerator.is_null() {
                    enumerator = create_enumerator();
                }
                let result = match selector {
                    None => default_output_name(enumerator).map(Some),
                    Some(selector) => output_name(enumerator, selector),
                };
                if result.is_err() && !enumerator.is_null() {
                    unsafe { (*enumerator).Release() };
                    enumerator = ptr::null_mut();
                }
                let name = result.unwrap_or_default();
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

fn default_output_name(enumerator: *mut IMMDeviceEnumerator) -> Result<String, ()> {
    unsafe {
        let enumerator = enumerator.as_ref().ok_or(())?;
        let mut device = ptr::null_mut();
        if !SUCCEEDED(enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia, &mut device))
            || device.is_null()
        {
            return Err(());
        }
        let name = friendly_name(&*device);
        (*device).Release();
        name
    }
}

fn output_name(enumerator: *mut IMMDeviceEnumerator, selector: &str) -> Result<Option<String>, ()> {
    unsafe {
        let enumerator = enumerator.as_ref().ok_or(())?;
        let mut devices = ptr::null_mut();
        if !SUCCEEDED(enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE, &mut devices))
            || devices.is_null()
        {
            return Err(());
        }
        let mut count = 0;
        let result = if SUCCEEDED((*devices).GetCount(&raw mut count)) {
            select_output(selector, count, |index| endpoint(&*devices, index))
        } else {
            Err(())
        };
        (*devices).Release();
        result
    }
}

fn endpoint(devices: &IMMDeviceCollection, index: u32) -> Result<(String, String), ()> {
    unsafe {
        let mut device = ptr::null_mut();
        if !SUCCEEDED(devices.Item(index, &mut device)) || device.is_null() {
            return Err(());
        }
        let mut id = ptr::null_mut();
        let endpoint_id = if SUCCEEDED((*device).GetId(&mut id)) {
            let text = wide_string(id);
            CoTaskMemFree(id.cast());
            text
        } else {
            None
        };
        let name = friendly_name(&*device);
        (*device).Release();
        Ok((endpoint_id.ok_or(())?, name?))
    }
}

fn friendly_name(device: &IMMDevice) -> Result<String, ()> {
    unsafe {
        let mut store: *mut IPropertyStore = ptr::null_mut();
        if !SUCCEEDED(device.OpenPropertyStore(STGM_READ, &mut store)) || store.is_null() {
            return Err(());
        }

        let mut value: PROPVARIANT = std::mem::zeroed();
        let name = if SUCCEEDED((*store).GetValue(&PKEY_Device_FriendlyName, &mut value))
            && value.vt as u32 == VT_LPWSTR
        {
            wide_string(*value.data.pwszVal())
        } else {
            None
        };
        PropVariantClear(&mut value);
        (*store).Release();
        name.ok_or(())
    }
}

unsafe fn wide_string(text: *const u16) -> Option<String> {
    if text.is_null() {
        return None;
    }
    let len = (0..).take_while(|&i| *text.add(i) != 0).count();
    Some(String::from_utf16_lossy(std::slice::from_raw_parts(
        text, len,
    )))
}

#[derive(Debug, PartialEq)]
enum Device<'a> {
    Default,
    Wasapi(&'a str),
    Other(&'a str),
}

fn parse_device(device: Option<&str>) -> Device<'_> {
    match device {
        None | Some("" | "auto" | "wasapi") => Device::Default,
        Some(device) => match device.strip_prefix("wasapi/").map(str::trim) {
            Some("") => Device::Default,
            Some(selector) => Device::Wasapi(selector),
            None => Device::Other(device),
        },
    }
}

fn wasapi_id(id: &str) -> &str {
    id.strip_prefix("{0.0.0.00000000}.").unwrap_or(id)
}

fn select_output(
    selector: &str,
    count: u32,
    mut endpoint: impl FnMut(u32) -> Result<(String, String), ()>,
) -> Result<Option<String>, ()> {
    if let Some(index) = selector.parse::<u32>().ok().filter(|&i| i < count) {
        return endpoint(index).map(|(_, name)| Some(name));
    }
    let selector = wasapi_id(selector);
    let mut by_name = None;
    for index in 0..count {
        let (id, name) = endpoint(index)?;
        if selector.eq_ignore_ascii_case(wasapi_id(&id)) {
            return Ok(Some(name));
        }
        if by_name.is_none() && selector == name.trim() {
            by_name = Some(name);
        }
    }
    Ok(by_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_default_without_a_pinned_device() {
        for device in [
            None,
            Some(""),
            Some("auto"),
            Some("wasapi"),
            Some("wasapi/"),
        ] {
            assert_eq!(parse_device(device), Device::Default);
        }
    }

    #[test]
    fn keeps_other_drivers_unchanged() {
        let device = "openal/Speakers";
        assert_eq!(parse_device(Some(device)), Device::Other(device));
    }

    fn resolve(device: &str) -> Option<String> {
        let Device::Wasapi(selector) = parse_device(Some(device)) else {
            panic!("expected a WASAPI selector");
        };
        let devices = [
            ("{0.0.0.00000000}.{1234}", "Speakers"),
            ("{0.0.0.00000000}.{abcd}", "USB Headphones"),
        ];
        select_output(selector, devices.len() as u32, |index| {
            let (id, name) = devices[index as usize];
            Ok((id.to_owned(), name.to_owned()))
        })
        .unwrap()
    }

    #[test]
    fn resolves_short_and_full_endpoint_ids_and_friendly_names() {
        for device in [
            "wasapi/{ABCD}",
            "wasapi/{0.0.0.00000000}.{AbCd}",
            "wasapi/USB Headphones",
        ] {
            assert_eq!(resolve(device).as_deref(), Some("USB Headphones"));
        }
    }

    #[test]
    fn uses_zero_based_active_device_indices() {
        assert_eq!(resolve("wasapi/0").as_deref(), Some("Speakers"));
        assert_eq!(resolve("wasapi/1").as_deref(), Some("USB Headphones"));
        assert_eq!(resolve("wasapi/2"), None);
    }

    #[test]
    fn prefers_an_endpoint_id_over_an_earlier_name_match() {
        let name = select_output("{abcd}", 2, |index| match index {
            0 => Ok(("{1234}".into(), "{abcd}".into())),
            _ => Ok(("{abcd}".into(), "Headphones".into())),
        });
        assert_eq!(name.unwrap().as_deref(), Some("Headphones"));
    }

    #[test]
    fn distinguishes_a_missing_endpoint_from_enumeration_failure() {
        assert_eq!(resolve("wasapi/{missing}"), None);
        assert_eq!(select_output("{missing}", 1, |_| Err(())), Err(()));
    }
}
