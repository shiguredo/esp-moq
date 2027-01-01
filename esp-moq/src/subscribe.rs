//! MOQT セッションでイベントタイムラインを受信する

use bytes::Bytes;
use shiguredo_moqt::decoder::MessageDecoder;
use shiguredo_moqt::message::common::TrackNamespace;
use shiguredo_moqt::msf::{MsfCompression, decode_event_timeline};
use shiguredo_moqt::parameter::DEFAULT_MAX_CONTROL_MESSAGE_SIZE;
use shiguredo_moqt::session::types::{DataStreamId, TrackDataAcceptance};
use shiguredo_moqt::stream::decoder::SubgroupStreamDecoder;
use shiguredo_moqt::stream::{DataStreamType, classify_data_stream_type};

use crate::moqt_client::{DataPlaneHandle, MoqtClient};
use crate::transport::{RecvChunk, RecvStream, StreamAcceptor};

/// イベントタイムラインのトラック名 (固定)
pub const EVENTS_TRACK_NAME: &[u8] = b"events";

/// イベントタイムラインのトラックを購読する
///
/// メッセージ機能は受信専用であり、トラック名は [`EVENTS_TRACK_NAME`] に固定する。
pub async fn subscribe_events(
    client: &mut MoqtClient,
    namespace: &TrackNamespace,
) -> Result<(), String> {
    client
        .subscribe_track(namespace.clone(), EVENTS_TRACK_NAME.to_vec())
        .await
        .map(|_| ())
        .map_err(|error| format!("failed to SUBSCRIBE events: {error}"))
}

/// 受信したイベントタイムラインのメッセージをコールバックへ渡す
pub async fn receive_event_messages<F>(
    mut acceptor: StreamAcceptor,
    data_plane: DataPlaneHandle,
    mut on_message: F,
) -> Result<(), String>
where
    F: FnMut(String) + Send,
{
    loop {
        let Some(mut stream) = acceptor
            .accept_recv_stream()
            .await
            .map_err(|error| format!("failed to accept a data stream: {error}"))?
        else {
            return Ok(());
        };
        if let Err(error) = receive_event_stream(&mut stream, &data_plane, &mut on_message).await {
            tracing::warn!("failed to receive an events stream: {error}");
        }
    }
}

/// 1 本の data stream からイベントタイムラインのメッセージを読み出す
async fn receive_event_stream<F>(
    stream: &mut RecvStream,
    data_plane: &DataPlaneHandle,
    on_message: &mut F,
) -> Result<(), String>
where
    F: FnMut(String) + Send,
{
    let stream_id = DataStreamId(stream.stream_id());
    let mut stream_type_decoder = MessageDecoder::new(DEFAULT_MAX_CONTROL_MESSAGE_SIZE);
    let mut buffered = Vec::new();
    let stream_type_id = loop {
        if let Some(value) = stream_type_decoder
            .try_decode_varint()
            .map_err(|error| format!("failed to decode the stream type: {error}"))?
        {
            break value;
        }
        match stream
            .receive_chunk()
            .await
            .map_err(|error| format!("failed to read the stream type: {error}"))?
        {
            RecvChunk::Data(data) => {
                buffered.extend_from_slice(&data);
                stream_type_decoder.push(&data);
            }
            RecvChunk::End(_) => return Ok(()),
        }
    };
    data_plane
        .recv_data_stream_type(stream_id, stream_type_id)
        .map_err(|error| format!("failed to register the data stream type: {error}"))?;
    if classify_data_stream_type(stream_type_id) != Some(DataStreamType::Subgroup) {
        return Ok(());
    }

    let mut decoder = SubgroupStreamDecoder::new();
    decoder.push_bytes(Bytes::from(buffered));
    let header = loop {
        if let Some(header) = decoder
            .try_decode_header()
            .map_err(|error| format!("failed to decode a subgroup header: {error}"))?
        {
            break header;
        }
        match stream
            .receive_chunk()
            .await
            .map_err(|error| format!("failed to read a subgroup header: {error}"))?
        {
            RecvChunk::Data(data) => decoder.push_bytes(data),
            RecvChunk::End(_) => return Ok(()),
        }
    };
    let acceptance = data_plane
        .recv_subgroup_header(stream_id, &header)
        .map_err(|error| format!("failed to register a subgroup header: {error}"))?;
    if acceptance != TrackDataAcceptance::Accepted {
        return Ok(());
    }

    loop {
        let object = match decoder
            .try_decode_object()
            .map_err(|error| format!("failed to decode a subgroup object: {error}"))?
        {
            Some(object) => object,
            None => match stream
                .receive_chunk()
                .await
                .map_err(|error| format!("failed to read a subgroup object: {error}"))?
            {
                RecvChunk::Data(data) => {
                    decoder.push_bytes(data);
                    continue;
                }
                RecvChunk::End(_) => return Ok(()),
            },
        };
        let object_acceptance = data_plane
            .recv_subgroup_object(stream_id, &object)
            .map_err(|error| format!("failed to register a subgroup object: {error}"))?;
        if object.payload_length == 0 {
            continue;
        }
        let payload = loop {
            if let Some(payload) = decoder.try_read_payload() {
                break payload;
            }
            match stream
                .receive_chunk()
                .await
                .map_err(|error| format!("failed to read a subgroup payload: {error}"))?
            {
                RecvChunk::Data(data) => decoder.push_bytes(data),
                RecvChunk::End(_) => return Ok(()),
            }
        };
        if object_acceptance != TrackDataAcceptance::Accepted || payload.is_empty() {
            continue;
        }
        let compression = if payload.starts_with(&[0x1f, 0x8b]) {
            MsfCompression::Gzip
        } else {
            MsfCompression::None
        };
        let timeline = decode_event_timeline(&payload, compression)
            .map_err(|error| format!("failed to decode the event timeline: {error}"))?;
        for entry in timeline.0 {
            if let Some(text) = extract_text(&entry.data_raw) {
                on_message(text);
            }
        }
    }
}

/// devtools のメッセージ形式 `{ "text": "..." }` から text を取り出す
fn extract_text(data_raw: &[u8]) -> Option<String> {
    let text = core::str::from_utf8(data_raw).ok()?;
    let key = text.find("\"text\"")?;
    let rest = &text[key + 6..];
    let colon = rest.find(':')?;
    let rest = rest[colon + 1..].trim_start();
    let mut characters = rest.strip_prefix('"')?.chars();
    let mut output = String::new();
    loop {
        match characters.next()? {
            '"' => return Some(output),
            '\\' => match characters.next()? {
                '"' => output.push('"'),
                '\\' => output.push('\\'),
                '/' => output.push('/'),
                'b' => output.push('\u{0008}'),
                'f' => output.push('\u{000c}'),
                'n' => output.push('\n'),
                'r' => output.push('\r'),
                't' => output.push('\t'),
                'u' => {
                    let mut value = 0u32;
                    for _ in 0..4 {
                        value = value * 16 + characters.next()?.to_digit(16)?;
                    }
                    output.push(char::from_u32(value)?);
                }
                _ => return None,
            },
            character => output.push(character),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::extract_text;

    #[test]
    fn extracts_devtools_message_text() {
        assert_eq!(
            extract_text(br#"{"text":"hello"}"#),
            Some("hello".to_owned())
        );
    }

    #[test]
    fn extracts_escaped_message_text() {
        assert_eq!(
            extract_text(br#"{"text":"line1\nline2 \"quoted\""}"#),
            Some("line1\nline2 \"quoted\"".to_owned())
        );
    }
}
