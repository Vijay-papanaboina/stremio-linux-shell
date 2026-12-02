pub mod event;
mod request;
mod response;

use event::IpcEvent;
use response::IpcMessageResponse;
use tracing::warn;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const TRANSPORT_NAME: &str = "transport";

pub fn parse_request(data: &str) -> Result<IpcEvent, ()> {
    IpcEvent::try_from(data).map_err(|e| warn!("{e}"))
}

pub fn create_response(event: IpcEvent) -> String {
    let message = IpcMessageResponse::try_from(event).ok();
    serde_json::to_string(&message).expect("Failed to convert IpcMessage to string")
}

pub fn create_init_response(downloads_supported: bool) -> String {
    response::create_init_response(downloads_supported)
}

pub fn create_signal(name: &str, data: impl serde::Serialize) -> String {
    serde_json::json!({
        "id": 1,
        "type": 1,
        "object": TRANSPORT_NAME,
        "args": [name, data],
    })
    .to_string()
}
