use serde::{Deserialize, Serialize};
use serde_json::{self, json};
use std::cell::RefCell;

use crate::stremio_app::gpu_video_processing;

const VERSION: &str = env!("CARGO_PKG_VERSION");

pub type Channel = RefCell<Option<(flume::Sender<String>, flume::Receiver<String>)>>;

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheDirectoryRequest {
    pub request_id: u64,
    pub server_url: String,
    pub directory: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct RPCRequest {
    pub id: u64,
    pub args: Option<Vec<serde_json::Value>>,
}

impl RPCRequest {
    pub fn is_handshake(&self) -> bool {
        self.id == 0
    }
    pub fn get_method(&self) -> Option<&str> {
        self.args
            .as_ref()
            .and_then(|args| args.first())
            .and_then(|arg| arg.as_str())
    }
    pub fn get_params(&self) -> Option<&serde_json::Value> {
        self.args
            .as_ref()
            .and_then(|args| if args.len() > 1 { Some(&args[1]) } else { None })
    }
}
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct RPCResponseDataTransport {
    pub properties: Vec<Vec<String>>,
    pub signals: Vec<String>,
    pub methods: Vec<Vec<String>>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct RPCResponseData {
    pub transport: RPCResponseDataTransport,
}

#[derive(Default, Serialize, Deserialize, Debug, Clone)]
pub struct RPCResponse {
    pub id: u64,
    pub object: String,
    #[serde(rename = "type")]
    pub response_type: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<RPCResponseData>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<serde_json::Value>,
}

impl RPCResponse {
    pub fn get_handshake(streaming_server_url: Option<&str>, mpv_config: Option<&str>) -> String {
        let resp = RPCResponse {
            id: 0,
            object: "transport".to_string(),
            response_type: 3,
            data: Some(RPCResponseData {
                transport: RPCResponseDataTransport {
                    properties: vec![
                        vec![],
                        vec![
                            "".to_string(),
                            "shellVersion".to_string(),
                            "".to_string(),
                            VERSION.to_string(),
                        ],
                        vec![
                            "".to_string(),
                            "gpuVideoProcessing".to_string(),
                            "".to_string(),
                            gpu_video_processing::gpu_video_processing_supported().to_string(),
                        ],
                        vec![
                            "".to_string(),
                            "cacheDirectoryPicker".to_string(),
                            "".to_string(),
                            streaming_server_url.is_some().to_string(),
                        ],
                        vec![
                            "".to_string(),
                            "streamingServerUrl".to_string(),
                            "".to_string(),
                            streaming_server_url.unwrap_or_default().to_string(),
                        ],
                        vec![
                            "".to_string(),
                            "nativeInterfaceScale".to_string(),
                            "".to_string(),
                            "true".to_string(),
                        ],
                        vec![
                            "".to_string(),
                            "pictureInPicture".to_string(),
                            "".to_string(),
                            "true".to_string(),
                        ],
                        vec![
                            "".to_string(),
                            "nativeAssSubtitles".to_string(),
                            "".to_string(),
                            "true".to_string(),
                        ],
                        vec![
                            "".to_string(),
                            "audioPassthrough".to_string(),
                            "".to_string(),
                            "true".to_string(),
                        ],
                        vec![
                            "".to_string(),
                            "embeddedChapters".to_string(),
                            "".to_string(),
                            "true".to_string(),
                        ],
                        vec![
                            "".to_string(),
                            "mpvConfig".to_string(),
                            "".to_string(),
                            mpv_config.unwrap_or_default().to_string(),
                        ],
                    ],
                    signals: vec![],
                    methods: vec![vec!["onEvent".to_string(), "".to_string()]],
                },
            }),
            ..Default::default()
        };
        serde_json::to_string(&resp).expect("Cannot build response")
    }
    pub fn response_message(msg: Option<serde_json::Value>) -> String {
        let resp = RPCResponse {
            id: 1,
            object: "transport".to_string(),
            response_type: 1,
            args: msg,
            ..Default::default()
        };
        serde_json::to_string(&resp).expect("Cannot build response")
    }
    pub fn visibility_change(visible: bool, visibility: u32, is_full_screen: bool) -> String {
        Self::response_message(Some(json!(["win-visibility-changed" ,{
            "visible": visible,
            "visibility": visibility,
            "isFullscreen": is_full_screen
        }])))
    }
    pub fn state_change(state: u32) -> String {
        Self::response_message(Some(json!(["win-state-changed" ,{
            "state": state,
        }])))
    }
    pub fn update_available() -> String {
        Self::response_message(Some(json!(["autoupdater-show-notif"])))
    }
    pub fn discord_status(connected: bool) -> String {
        Self::response_message(Some(json!(["discord-status", {
            "connected": connected,
        }])))
    }
    pub fn audio_output_changed(name: Option<&str>) -> String {
        Self::response_message(Some(json!(["audio-output-changed", {
            "name": name,
        }])))
    }
    pub fn pip_change(enabled: bool) -> String {
        Self::response_message(Some(json!(["win-pip-changed", { "enabled": enabled }])))
    }
    pub fn media_key(action: &str) -> String {
        Self::response_message(Some(json!(["media-key", action])))
    }
    pub fn cache_directory_selected(
        request_id: u64,
        result: Result<Option<String>, String>,
    ) -> String {
        Self::path_selected("cache-directory-selected", request_id, result)
    }
    pub fn mpv_config_selected(request_id: u64, result: Result<Option<String>, String>) -> String {
        Self::path_selected("mpv-config-selected", request_id, result)
    }
    fn path_selected(
        event: &str,
        request_id: u64,
        result: Result<Option<String>, String>,
    ) -> String {
        let (path, error) = match result {
            Ok(path) => (path, None),
            Err(error) => (None, Some(error)),
        };
        Self::response_message(Some(json!([event, {
            "requestId": request_id,
            "path": path,
            "error": error,
        }])))
    }
}
