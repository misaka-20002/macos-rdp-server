//! Between IronRDP's clipboard channel (MS-RDPECLIP), which the connection service has, and the clipboard of macrdp, which
//! the agent runs as if the channel were there.

use ironrdp_cliprdr::backend::{ClipboardMessage, CliprdrBackend};
use ironrdp_cliprdr::pdu::{
    ClipboardFileAttributes, ClipboardFormat, ClipboardFormatId, ClipboardFormatName, ClipboardGeneralCapabilityFlags,
    FileContentsFlags, FileContentsRequest, FileContentsResponse, FileDescriptor, FormatDataRequest, FormatDataResponse,
    LockDataId, OwnedFormatDataResponse,
};
use link::clipboard::{File, Format, Message};
use serde::de::DeserializeOwned;
use serde::Serialize;
use tracing::{info, warn};

type Whole = (Message, Vec<u8>);

fn list(message: Message, list: &impl Serialize) -> Whole {
    // It has no maps, so this can't fail.
    (message, serde_json::to_vec(list).unwrap_or_default())
}

fn parsed<T: DeserializeOwned>(bytes: &[u8]) -> Vec<T> {
    serde_json::from_slice(bytes).unwrap_or_else(|error| {
        warn!(%error, "clipboard: a list that isn't one");
        Vec::new()
    })
}

fn copied(formats: &[ClipboardFormat]) -> Whole {
    let format = |format: &ClipboardFormat| Format {
        id: format.id().value(),
        name: format.name().map(|name| name.value().to_owned()),
    };
    list(Message::Copied, &formats.iter().map(format).collect::<Vec<_>>())
}

fn formats(bytes: &[u8]) -> Vec<ClipboardFormat> {
    let format = |Format { id, name }| {
        let format = ClipboardFormat::new(ClipboardFormatId::new(id));
        match name {
            Some(name) => format.with_name(ClipboardFormatName::new(name)),
            None => format,
        }
    };
    parsed(bytes).into_iter().map(format).collect()
}

fn copied_files(files: &[FileDescriptor], lock: Option<u32>) -> Whole {
    let file = |file: &FileDescriptor| File {
        name: file.name.clone(),
        folder: file.relative_path.clone(),
        attributes: file.attributes.map(|attributes| attributes.bits()),
        written: file.last_write_time,
        size: file.file_size,
    };
    list(Message::Files { lock }, &files.iter().map(file).collect::<Vec<_>>())
}

fn files(bytes: &[u8]) -> Vec<FileDescriptor> {
    let file = |file: File| {
        let mut descriptor = FileDescriptor::new(file.name);
        descriptor.relative_path = file.folder;
        descriptor.attributes = file.attributes.map(ClipboardFileAttributes::from_bits_retain);
        descriptor.last_write_time = file.written;
        descriptor.file_size = file.size;
        descriptor
    };
    parsed(bytes).into_iter().map(file).collect()
}

fn data(response: FormatDataResponse<'_>) -> Whole {
    let ok = !response.is_error();
    let bytes = response.into_data().into_owned();
    if bytes.len() > link::MAX_BYTES {
        warn!(bytes = bytes.len(), "clipboard: what was copied is too large");
        return (Message::Data { ok: false }, Vec::new());
    }
    (Message::Data { ok }, bytes)
}

fn data_response(ok: bool, bytes: Vec<u8>) -> OwnedFormatDataResponse {
    if ok { FormatDataResponse::new_data(bytes) } else { FormatDataResponse::new_error() }
}

fn file_data(response: &FileContentsResponse<'_>) -> Whole {
    (Message::FileData { stream: response.stream_id(), ok: !response.is_error() }, response.data().to_vec())
}

fn file_response(stream: u32, ok: bool, bytes: Vec<u8>) -> FileContentsResponse<'static> {
    if ok { FileContentsResponse::new_data_response(stream, bytes) } else { FileContentsResponse::new_error(stream) }
}

fn ask_file(request: &FileContentsRequest) -> Message {
    Message::AskFile {
        stream: request.stream_id,
        index: request.index,
        what: request.flags.bits(),
        position: request.position,
        length: request.requested_size,
        lock: request.data_id,
    }
}

/// The part of the channel's work that doesn't need a clipboard: gives what the client does to `to`.
pub struct Forward<F>(pub F);

impl<F> core::fmt::Debug for Forward<F> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Forward")
    }
}

impl<F: 'static> ironrdp_core::AsAny for Forward<F> {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn core::any::Any {
        self
    }
}

impl<F: FnMut(Message, Vec<u8>) + Send + 'static> Forward<F> {
    fn send(&mut self, (message, bytes): Whole) {
        (self.0)(message, bytes);
    }

    fn just(&mut self, message: Message) {
        self.send((message, Vec::new()));
    }
}

impl<F: FnMut(Message, Vec<u8>) + Send + 'static> CliprdrBackend for Forward<F> {
    fn temporary_directory(&self) -> &str {
        "/tmp"
    }
    /// Those of macrdp's clipboard, which says why.
    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED
            | ClipboardGeneralCapabilityFlags::FILECLIP_NO_FILE_PATHS
            | ClipboardGeneralCapabilityFlags::CAN_LOCK_CLIPDATA
            | ClipboardGeneralCapabilityFlags::HUGE_FILE_SUPPORT_ENABLED
    }
    /// The client's first list follows at once.
    fn on_ready(&mut self) {}
    fn on_request_format_list(&mut self) {}
    fn on_process_negotiated_capabilities(&mut self, capabilities: ClipboardGeneralCapabilityFlags) {
        info!(?capabilities, "the client has a clipboard");
    }
    fn on_format_list_response(&mut self, ok: bool) {
        self.just(Message::Taken { ok });
    }
    fn on_remote_copy(&mut self, available_formats: &[ClipboardFormat]) {
        self.send(copied(available_formats));
    }
    fn on_remote_file_list(&mut self, files: &[FileDescriptor], clip_data_id: Option<u32>) {
        self.send(copied_files(files, clip_data_id));
    }
    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        self.just(Message::Ask { format: request.format.value() });
    }
    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        self.send(data(response));
    }
    fn on_file_contents_request(&mut self, request: FileContentsRequest) {
        self.just(ask_file(&request));
    }
    fn on_file_contents_response(&mut self, response: FileContentsResponse<'_>) {
        self.send(file_data(&response));
    }
    fn on_lock(&mut self, data_id: LockDataId) {
        self.just(Message::Lock { id: data_id.0 });
    }
    fn on_unlock(&mut self, data_id: LockDataId) {
        self.just(Message::Unlock { id: data_id.0 });
    }
    fn on_outgoing_locks_expired(&mut self, clip_data_ids: &[LockDataId]) {
        self.just(Message::Expired { locks: clip_data_ids.iter().map(|id| id.0).collect() });
    }
}

/// Tells a clipboard what the client did.
pub fn deliver(to: &mut dyn CliprdrBackend, message: Message, bytes: Vec<u8>) {
    match message {
        Message::Copied => to.on_remote_copy(&formats(&bytes)),
        Message::Files { lock } => to.on_remote_file_list(&files(&bytes), lock),
        Message::Taken { ok } => to.on_format_list_response(ok),
        Message::Ask { format } => to.on_format_data_request(FormatDataRequest { format: ClipboardFormatId::new(format) }),
        Message::Data { ok } => to.on_format_data_response(data_response(ok, bytes)),
        Message::AskFile { .. } => {
            if let Some(request) = file_request(&message) {
                to.on_file_contents_request(request);
            }
        }
        Message::FileData { stream, ok } => to.on_file_contents_response(file_response(stream, ok, bytes)),
        Message::Lock { id } => to.on_lock(LockDataId(id)),
        Message::Unlock { id } => to.on_unlock(LockDataId(id)),
        Message::Expired { locks } => {
            to.on_outgoing_locks_expired(&locks.into_iter().map(LockDataId).collect::<Vec<_>>());
        }
    }
}

fn file_request(message: &Message) -> Option<FileContentsRequest> {
    let Message::AskFile { stream, index, what, position, length, lock } = *message else { return None };
    Some(FileContentsRequest {
        stream_id: stream,
        index,
        flags: FileContentsFlags::from_bits_retain(what),
        position,
        requested_size: length,
        data_id: lock,
    })
}

/// What a clipboard wants to send to the client.
pub fn outgoing(message: ClipboardMessage) -> Option<Whole> {
    Some(match message {
        ClipboardMessage::SendInitiateCopy(formats) => copied(&formats),
        ClipboardMessage::SendInitiateFileCopy(files) => copied_files(&files, None),
        ClipboardMessage::SendFormatData(response) => data(response),
        ClipboardMessage::SendInitiatePaste(format) => (Message::Ask { format: format.value() }, Vec::new()),
        ClipboardMessage::SendFileContentsRequest(request) => (ask_file(&request), Vec::new()),
        ClipboardMessage::SendFileContentsResponse(response) => file_data(&response),
        ClipboardMessage::Error(error) => {
            warn!(%error, "clipboard");
            return None;
        }
    })
}

/// The same for the channel. None for what only a client says.
pub fn to_channel(message: Message, bytes: Vec<u8>) -> Option<ClipboardMessage> {
    Some(match message {
        Message::Copied => ClipboardMessage::SendInitiateCopy(formats(&bytes)),
        Message::Files { .. } => ClipboardMessage::SendInitiateFileCopy(files(&bytes)),
        Message::Data { ok } => ClipboardMessage::SendFormatData(data_response(ok, bytes)),
        Message::Ask { format } => ClipboardMessage::SendInitiatePaste(ClipboardFormatId::new(format)),
        Message::AskFile { .. } => ClipboardMessage::SendFileContentsRequest(file_request(&message)?),
        Message::FileData { stream, ok } => ClipboardMessage::SendFileContentsResponse(file_response(stream, ok, bytes)),
        Message::Taken { .. } | Message::Lock { .. } | Message::Unlock { .. } | Message::Expired { .. } => return None,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    /// What a client does arrives at a clipboard as it was: here at another `Forward`.
    #[test]
    fn everything_arrives_as_it_was() {
        let there: Arc<Mutex<Vec<Whole>>> = Arc::default();
        let log = Arc::clone(&there);
        let mut clipboard = Forward(move |message, bytes| log.lock().unwrap().push((message, bytes)));
        let file = File {
            name: "a.txt".into(),
            folder: Some("Folder\\sub".into()),
            attributes: Some(0x20),
            written: Some(7),
            size: Some(1 << 40),
        };
        let html = Format { id: 0xC001, name: Some("HTML Format".into()) };
        let all = vec![
            list(Message::Copied, &[Format { id: 13, name: None }, html]),
            list(Message::Files { lock: Some(3) }, &[file]),
            (Message::Taken { ok: false }, vec![]),
            (Message::Ask { format: 13 }, vec![]),
            (Message::Data { ok: true }, vec![1, 2]),
            (Message::Data { ok: false }, vec![]),
            (
                Message::AskFile { stream: 1, index: 2, what: 2, position: 1 << 33, length: 4, lock: Some(5) },
                vec![],
            ),
            (Message::FileData { stream: 1, ok: true }, vec![3]),
            (Message::FileData { stream: 1, ok: false }, vec![]),
            (Message::Lock { id: 1 }, vec![]),
            (Message::Unlock { id: 1 }, vec![]),
            (Message::Expired { locks: vec![1, 2] }, vec![]),
        ];
        for (message, bytes) in all.clone() {
            deliver(&mut clipboard, message, bytes);
        }
        assert_eq!(*there.lock().unwrap(), all);
        // And the other way, for what goes there.
        for (message, bytes) in all {
            let Some(sent) = to_channel(message.clone(), bytes.clone()) else { continue };
            let message = if let Message::Files { .. } = message { Message::Files { lock: None } } else { message };
            assert_eq!(outgoing(sent), Some((message, bytes)));
        }
    }
}
