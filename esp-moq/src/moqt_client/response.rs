//! peer からの要求への応答と FETCH 応答ストリームの writer

use bytes::Bytes;
use shiguredo_moqt::{
    message::ErrorDetails, message::ReasonPhrase, message::common::Location,
    message_parameter::MessageParameters, session::types::DataStreamId,
    session::types::DataStreamResetReason, stream::encoder::FetchObjectInput,
    stream::encoder::FetchStreamEncoder, stream::fetch::FetchHeader,
    stream::fetch::FetchPriorContext, stream::fetch::FetchStreamEntry,
    stream::fetch::FetchStreamObject, stream::fetch::FetchSubgroupIdMode,
    track_properties::TrackProperties,
};

use crate::error::{Result, TransportError};

use super::client::MoqtClient;
use super::data_plane::DataPlaneHandle;
use super::driver::lock_session;

/// FETCH 応答ストリームの writer (publisher 側)
///
/// [`MoqtClient::open_fetch_response`] または [`MoqtClient::open_fill_fetch_response`] が返す。
/// 1 本の uni stream に Object と End of Range、End of Group / End of Track の marker を
/// 順に書き、[`FetchResponseWriter::finish`] で FIN する。
///
/// End of Range は「直前に書いた entry の Location から自分の Location までの区間」を表すため
/// (draft-ietf-moq-transport-23 §11.4.2 (End of Range))、書く順序と Location は呼び出し側が決める。
/// End of Group / End of Track は ID を持たず、直前に書いた Object が Group / Track の
/// 最終 Object であることだけを示す (draft-ietf-moq-transport-23 §11.4.2.2 (Prior Object
/// Fields))。どちらを書くかは、応答末尾の Object が Group / Track の終端と分かっている
/// 場合に呼び出し側が決める。
pub struct FetchResponseWriter {
    /// 応答を書く送信ストリーム
    stream: crate::transport::SendStream,
    /// Session へ data stream の状態を通知するハンドル
    data_plane: DataPlaneHandle,
    /// 応答 stream の ID (Session への通知と終了に使う)
    stream_id: DataStreamId,
    /// Object と End of Range、marker のエンコーダ (直前の Location を保持する)
    encoder: FetchStreamEncoder,
}

/// End of Range の種類
#[derive(Debug, Clone, Copy)]
enum EndOfRangeKind {
    /// その範囲に Object が存在しない
    NonExistent,
    /// その範囲に Object が存在するか不明
    Unknown,
    /// その範囲の Object は Gone
    Gone,
}

impl FetchResponseWriter {
    /// Object を 1 件書く
    ///
    /// `properties_data` は Properties Length varint を含む生バイト列である
    /// (draft-ietf-moq-transport-23 §11.1.2 (Object Properties))。
    /// `input.has_properties` が true のときだけ渡す。
    ///
    /// # Errors
    ///
    /// エンコードの規則 (delta encoding / Group Order / Publisher Priority) に反する場合は
    /// [`TransportError`] になる。
    pub async fn write_object(
        &mut self,
        input: &FetchObjectInput,
        payload: &[u8],
        properties_data: Option<&[u8]>,
    ) -> Result<()> {
        self.write_object_bytes(input, Bytes::copy_from_slice(payload), properties_data)
            .await
    }

    /// 所有 `Bytes` の Object を 1 件書く
    ///
    /// Object のヘッダーと payload を連結せずに tobi-quic へ渡す。payload を
    /// すでに `Bytes` で持っている場合はこちらを使うとコピーされない。
    pub async fn write_object_bytes(
        &mut self,
        input: &FetchObjectInput,
        payload: Bytes,
        properties_data: Option<&[u8]>,
    ) -> Result<()> {
        // 要求範囲の検証を encode より先に行い、拒否時に encoder の直前 Location を進めない
        let location = Location {
            group_id: input.group_id,
            object_id: input.object_id,
        };
        self.data_plane
            .send_fetch_object(self.stream_id, &location)?;
        let mut header = Vec::new();
        self.encoder
            .encode_object(input, properties_data, &mut header)
            .map_err(|e| TransportError::Internal(format!("fetch object encode: {e}")))?;
        let chunks = [Bytes::from(header), payload];
        self.stream.send_owned_chunks(&chunks).await?;
        Ok(())
    }

    /// End of Non-Existent Range を書く
    ///
    /// 直前までに書いた entry の Location から `location` までの区間の Object が
    /// 「存在しない」ことを示す (draft-ietf-moq-transport-23 §11.4.2 (End of Range))。
    /// §3.2.2 は「存在しない範囲と不明な範囲に分割する」用途に限って使ってよいとしている。
    ///
    /// # Errors
    ///
    /// エンコードの規則 (直前の Location との順序など) に反する場合は [`TransportError`] になる。
    pub async fn write_end_of_non_existent_range(&mut self, location: Location) -> Result<()> {
        self.write_end_of_range(location, EndOfRangeKind::NonExistent)
            .await
    }

    /// End of Unknown Range を書く
    ///
    /// 直前までに書いた entry の Location から `location` までの区間が「不明」であることを示す
    /// (draft-ietf-moq-transport-23 §11.4.2 (End of Range))。
    ///
    /// # Errors
    ///
    /// エンコードの規則 (直前の Location との順序など) に反する場合は [`TransportError`] になる。
    pub async fn write_end_of_unknown_range(&mut self, location: Location) -> Result<()> {
        self.write_end_of_range(location, EndOfRangeKind::Unknown)
            .await
    }

    /// End of Gone Range を書く
    ///
    /// 直前までに書いた entry の Location から `location` までの区間の Object が「Gone」で
    /// あることを示す (draft-ietf-moq-transport-23 §11.4.2 (End of Range) / §11.4.1 Table 8)。
    /// Gone は元の publisher が再配送できないが存在自体を否定しない状態である
    /// (同 §2.1.2 (Object States))。元の publisher が再起動で state を失った過去や、
    /// 保持期間を過ぎて再配送できない過去は、存在しないと断定せずこの指示で通知する。
    /// 存在しないと確定した範囲には [`FetchResponseWriter::write_end_of_non_existent_range`] を
    /// 使う。Gone の範囲に含まれる Location の Object を後から受け取っても矛盾ではないため
    /// (同 §2.1.2)、書き手は両者を混同しないこと。
    ///
    /// # Errors
    ///
    /// エンコードの規則 (直前の Location との順序など) に反する場合は [`TransportError`] になる。
    pub async fn write_end_of_gone_range(&mut self, location: Location) -> Result<()> {
        self.write_end_of_range(location, EndOfRangeKind::Gone)
            .await
    }

    /// 種類に応じた End of Range を書く
    async fn write_end_of_range(&mut self, location: Location, kind: EndOfRangeKind) -> Result<()> {
        self.data_plane.send_fetch_end_of_range(self.stream_id)?;
        let mut buf = Vec::new();
        let encoded = match kind {
            EndOfRangeKind::NonExistent => self.encoder.encode_end_of_non_existent_range(
                location.group_id,
                location.object_id,
                &mut buf,
            ),
            EndOfRangeKind::Unknown => self.encoder.encode_end_of_unknown_range(
                location.group_id,
                location.object_id,
                &mut buf,
            ),
            EndOfRangeKind::Gone => self.encoder.encode_end_of_gone_range(
                location.group_id,
                location.object_id,
                &mut buf,
            ),
        };
        encoded.map_err(|e| TransportError::Internal(format!("fetch end of range encode: {e}")))?;
        self.stream.send_owned(buf).await?;
        Ok(())
    }

    /// End of Group を書く
    ///
    /// 直前までに書いた Object がその Group の最終 Object であることを示す
    /// (draft-ietf-moq-transport-23 §11.4.2.2 (Prior Object Fields))。marker は ID を持たない
    /// ため、書けるのは直前の Object または End of Range がある場合だけである。書いた後は
    /// 同じ Group に Object を置けず、次の Object は新しい Group に置く必要がある。
    ///
    /// # Errors
    ///
    /// 直前の Object も End of Range も無い場合は [`TransportError`] になる。
    pub async fn write_end_of_group(&mut self) -> Result<()> {
        let mut buf = Vec::new();
        self.encoder
            .encode_end_of_group(&mut buf)
            .map_err(|e| TransportError::Internal(format!("fetch end of group encode: {e}")))?;
        self.stream.send_owned(buf).await?;
        Ok(())
    }

    /// End of Track を書く
    ///
    /// 直前までに書いた Object がその Track の最終 Object であることを示す
    /// (draft-ietf-moq-transport-23 §11.4.2.2 (Prior Object Fields))。End of Track は
    /// End of Group も意味し、書いた後は Object も End of Range も書けなくなる。
    /// 応答末尾の Object が Track の終端と分かっている場合に使う。
    ///
    /// # Errors
    ///
    /// 直前の Object も End of Range も無い場合は [`TransportError`] になる。
    pub async fn write_end_of_track(&mut self) -> Result<()> {
        let mut buf = Vec::new();
        self.encoder
            .encode_end_of_track(&mut buf)
            .map_err(|e| TransportError::Internal(format!("fetch end of track encode: {e}")))?;
        self.stream.send_owned(buf).await?;
        Ok(())
    }

    /// 応答を FIN で閉じる
    ///
    /// # Errors
    ///
    /// ストリームの終端に失敗した場合は [`TransportError`] になる。
    pub async fn finish(mut self) -> Result<()> {
        self.stream.finish().await?;
        self.data_plane
            .send_fetch_data_stream_closed(self.stream_id)?;
        Ok(())
    }
}

impl MoqtClient {
    /// peer から届いた要求に SUBSCRIBE_OK で応答する (publisher 側)
    ///
    /// draft-ietf-moq-transport-23 §9.3 (REQUEST_OK): SUBSCRIBE_OK は REQUEST_OK の別名であり、
    /// 応答は要求と同じ bidi request stream に載る。
    pub async fn send_subscribe_ok(
        &mut self,
        request_id: u64,
        track_alias: u64,
        parameters: MessageParameters,
        track_properties: TrackProperties,
    ) -> Result<()> {
        {
            let mut session = lock_session(&self.session);
            session
                .send_subscribe_ok(request_id, track_alias, parameters, track_properties)
                .map_err(|e| TransportError::Internal(format!("send_subscribe_ok: {e}")))?;
        }
        self.drain_events().await
    }

    /// peer から届いた FETCH の初回成功応答 (REQUEST_OK、別名 FETCH_OK) を送る (publisher 側)
    ///
    /// draft-ietf-moq-transport-23 §3.2.1 (Fetch Object Delivery): publisher は FETCH 応答用の
    /// uni stream を開き、FETCH_HEADER (要求の Request ID) に続けて Object を書く。
    /// Object の送信は §3.2 (Fetch) により FETCH_OK の前後どちらでもよい。
    ///
    /// 応答範囲の終端は Session が要求範囲と LARGEST_OBJECT から導出する (§3.2 (Fetch))。
    /// 自前のキャッシュ等で Track の Largest Object を把握している場合は `parameters` に
    /// LARGEST_OBJECT を載せること。Largest Object が要求範囲内なら応答はそこへ切り詰められ、
    /// LARGEST_OBJECT が応答に載る。範囲外なら要求で明示した End Location が終端になる。
    pub async fn send_fetch_ok(
        &mut self,
        request_id: u64,
        parameters: MessageParameters,
        track_properties: TrackProperties,
    ) -> Result<()> {
        {
            let mut session = lock_session(&self.session);
            session
                .send_fetch_ok(request_id, parameters, track_properties)
                .map_err(|e| TransportError::Internal(format!("send_fetch_ok: {e}")))?;
        }
        self.drain_events().await
    }

    /// peer から届いた REQUEST_UPDATE に REQUEST_OK で応答する
    ///
    /// draft-ietf-moq-transport-23 §9.5 (REQUEST_UPDATE): 受信側は必ず 1 通の
    /// REQUEST_OK または REQUEST_ERROR を返す。REQUEST_UPDATE_OK に載せる
    /// パラメータは無いため空で送る (LARGEST_OBJECT / EXPIRES は publisher が
    /// 状態を通知したい場合に載せるもので、本 example は購読状態を session 層に
    /// 持たせているため送らない)。
    pub async fn send_request_ok(&mut self, request_id: u64) -> Result<()> {
        {
            let mut session = lock_session(&self.session);
            session
                .send_request_ok(request_id, MessageParameters::new(), TrackProperties::new())
                .map_err(|e| TransportError::Internal(format!("send_request_ok: {e}")))?;
        }
        self.drain_events().await
    }

    /// peer から届いた要求を REQUEST_ERROR で拒否する (publisher 側)
    pub async fn send_request_error(
        &mut self,
        request_id: u64,
        error_code: u64,
        reason: &str,
    ) -> Result<()> {
        {
            let mut session = lock_session(&self.session);
            let phrase = ReasonPhrase::new(reason)
                .map_err(|e| TransportError::Internal(format!("reason phrase: {e}")))?;
            session
                .send_request_error(request_id, error_code, 0, phrase, ErrorDetails::new())
                .map_err(|e| TransportError::Internal(format!("send_request_error: {e}")))?;
        }
        self.drain_events().await
    }

    /// FETCH 応答ストリームを開き、Object を 1 件書いて FIN する (publisher 側)
    ///
    /// draft-ietf-moq-transport-23 §11.4.1 (Fetch Header): FETCH 応答は uni stream を開き、
    /// FETCH_HEADER (要求の Request ID) に続けて FETCH_STREAM_OBJECT を書く。
    /// 位置は最初の Object のため Group ID / Object ID を絶対値で載せる。
    pub async fn send_fetch_response(
        &mut self,
        request_id: u64,
        group_id: u64,
        object_id: u64,
        payload: &[u8],
        properties_data: Option<&[u8]>,
        publisher_priority: u8,
    ) -> Result<()> {
        let payload_len = payload.len() as u64;
        let payload = Bytes::copy_from_slice(payload);
        let data_plane = self.data_plane();
        self.finish_driver_work().await?;
        let mut stream = self.handle.open_send_stream().await?;
        let stream_id = DataStreamId(stream.stream_id());

        // Session に FETCH 応答 stream の open を通知する
        data_plane.send_fetch_header(stream_id, request_id)?;
        // 台帳に登録する
        self.idle_driver()
            .outgoing_fetch_streams
            .insert(stream_id.0, request_id);

        let mut header = Vec::new();
        header.extend_from_slice(&FetchHeader { request_id }.encode());
        let object = FetchStreamEntry::Object(FetchStreamObject {
            group_id: Some(group_id),
            subgroup_id: FetchSubgroupIdMode::Zero,
            object_id: Some(object_id),
            // 最初の Object は prior Object を持たないため Publisher Priority を明示する
            // (draft-ietf-moq-transport-23 §11.4.1.1 (Flags))
            publisher_priority: Some(publisher_priority),
            has_properties: properties_data.is_some(),
            is_datagram_origin: false,
            payload_length: payload_len,
        });
        object
            .encode(properties_data, FetchPriorContext::First, &mut header)
            .map_err(|e| TransportError::Internal(format!("fetch object encode: {e}")))?;

        data_plane.send_fetch_object(
            stream_id,
            &Location {
                group_id,
                object_id,
            },
        )?;
        let chunks = [Bytes::from(header), payload];
        stream.send_owned_chunks(&chunks).await?;
        stream.finish().await?;
        data_plane.send_fetch_data_stream_closed(stream_id)?;
        Ok(())
    }

    /// FETCH 応答ストリームを開き、FETCH_HEADER を書く (publisher 側)
    ///
    /// draft-ietf-moq-transport-23 §11.4.1 (Fetch Header): FETCH 応答は uni stream を開き、
    /// FETCH_HEADER (要求の Request ID) に続けて Object と End of Range を書く。
    /// [`send_fetch_response`](Self::send_fetch_response) が「Object 1 件で FIN」するのに対し、
    /// こちらは保持している複数の Object と End of Range を 1 本の stream に並べて書く。
    ///
    /// 返る [`FetchResponseWriter`] で Object と End of Range を書き、最後に
    /// [`FetchResponseWriter::finish`] で FIN する。
    pub async fn open_fetch_response(&mut self, request_id: u64) -> Result<FetchResponseWriter> {
        let data_plane = self.data_plane();
        self.finish_driver_work().await?;
        let mut stream = self.handle.open_send_stream().await?;
        let stream_id = DataStreamId(stream.stream_id());

        // Session に FETCH 応答 stream の open を通知する
        data_plane.send_fetch_header(stream_id, request_id)?;
        self.idle_driver()
            .outgoing_fetch_streams
            .insert(stream_id.0, request_id);

        let encoder = FetchStreamEncoder::new(request_id);
        stream.send_owned(encoder.encode_header()).await?;
        Ok(FetchResponseWriter {
            stream,
            data_plane,
            stream_id,
            encoder,
        })
    }

    /// fill fetch stream を開き、FETCH_HEADER を書く (publisher 側)
    ///
    /// draft-ietf-moq-transport-23 §3.4 (Fill Semantics) / §3.4.1 (Opening and Closing Fill
    /// Fetch Streams): fill fetch stream は起因メッセージの Request ID を載せた FETCH_HEADER に
    /// 続けて fill range の Object と End of Range を書き、FIN で閉じる。FETCH_OK は送らない。
    ///
    /// 返る [`FetchResponseWriter`] で Object と End of Range を書き、最後に
    /// [`FetchResponseWriter::finish`] で FIN する。`fill_request_id` には起因メッセージの
    /// Request ID (REQUEST_UPDATE 起因なら REQUEST_UPDATE 自身の Request ID) を渡す。
    /// `outgoing_fetch_streams` には登録せず、Session の `outgoing_fill` を
    /// `send_fill_fetch_header` / `send_fetch_data_stream_closed` で更新する
    /// (`send_fill_fetch_response` と同じ会計)。
    pub async fn open_fill_fetch_response(
        &mut self,
        fill_request_id: u64,
    ) -> Result<FetchResponseWriter> {
        let data_plane = self.data_plane();
        let mut stream = self.handle.open_send_stream().await?;
        let stream_id = DataStreamId(stream.stream_id());
        if let Err(e) = data_plane.send_fill_fetch_header(stream_id, fill_request_id) {
            // 開いた stream を閉じずに返すと、Session にも peer にも終端が伝わらない
            let _ = stream
                .reset(DataStreamResetReason::InternalError.error_code(), None)
                .await;
            return Err(e);
        }

        let encoder = FetchStreamEncoder::new(fill_request_id);
        let header = encoder.encode_header();
        if let Err(e) = stream.send_owned(header).await {
            // header 登録後に送信できなかった場合は transport と Session の双方を閉じる
            let _ = stream
                .reset(DataStreamResetReason::InternalError.error_code(), None)
                .await;
            let _ = data_plane.send_fetch_data_stream_closed(stream_id);
            return Err(e);
        }
        Ok(FetchResponseWriter {
            stream,
            data_plane,
            stream_id,
            encoder,
        })
    }

    /// fill fetch stream を開いてカタログ Object を 1 つ送る (publisher 側)
    ///
    /// draft-ietf-moq-transport-23 §3.4 (Fill Semantics) / §3.4.1 (Opening and Closing Fill Fetch
    /// Streams): `SessionEvent::OpenFillFetchStream` を受けた publisher は uni stream を開き、
    /// 起因メッセージの Request ID を載せた FETCH_HEADER に続けて fill range の Object を送り、
    /// FIN で閉じる。通常の FETCH 応答と異なり FETCH_OK は送らない。
    ///
    /// `outgoing_fetch_streams` には登録しない。peer の STOP_SENDING は Session が
    /// `outgoing_fill` を見て fill stream として吸収するため、FETCH 応答として扱うと
    /// subscription 側の会計が更新されない (`recv_data_stream_stop_sending` の doc 参照)。
    pub async fn send_fill_fetch_response(
        &mut self,
        fill_request_id: u64,
        group_id: u64,
        object_id: u64,
        payload: &[u8],
        publisher_priority: u8,
    ) -> Result<()> {
        let payload_len = payload.len() as u64;
        let payload = Bytes::copy_from_slice(payload);
        let data_plane = self.data_plane();
        let mut stream = self.handle.open_send_stream().await?;
        let stream_id = DataStreamId(stream.stream_id());
        if let Err(e) = data_plane.send_fill_fetch_header(stream_id, fill_request_id) {
            // 開いた stream を閉じずに返すと、Session にも peer にも終端が伝わらない
            let _ = stream
                .reset(DataStreamResetReason::InternalError.error_code(), None)
                .await;
            return Err(e);
        }

        let mut header = Vec::new();
        header.extend_from_slice(
            &FetchHeader {
                request_id: fill_request_id,
            }
            .encode(),
        );
        let object = FetchStreamEntry::Object(FetchStreamObject {
            group_id: Some(group_id),
            subgroup_id: FetchSubgroupIdMode::Zero,
            object_id: Some(object_id),
            // 最初の Object は prior Object を持たないため Publisher Priority を明示する
            publisher_priority: Some(publisher_priority),
            has_properties: false,
            is_datagram_origin: false,
            payload_length: payload_len,
        });
        object
            .encode(None, FetchPriorContext::First, &mut header)
            .map_err(|e| TransportError::Internal(format!("fill fetch object encode: {e}")))?;

        data_plane.send_fetch_object(
            stream_id,
            &Location {
                group_id,
                object_id,
            },
        )?;
        let chunks = [Bytes::from(header), payload];
        stream.send_owned_chunks(&chunks).await?;
        stream.finish().await?;
        data_plane.send_fetch_data_stream_closed(stream_id)?;
        Ok(())
    }

    /// 応答できない fill fetch stream を開き、FETCH_HEADER の直後で reset する (publisher 側)
    ///
    /// draft-ietf-moq-transport-23 §3.4.1 (Opening and Closing Fill Fetch Streams): fill fetch
    /// stream には REQUEST_ERROR が無いため、publisher は fill の失敗を reset で伝える。
    /// 「必要なら fill fetch stream を開き、FETCH_HEADER の直後で reset する」MUST があるため、
    /// 応答できない場合も stream を開いて reset する (無応答にすると peer が待ち続ける)。
    /// エラーコードは §12.5 (Stream Reset Error Codes) の `INTERNAL_ERROR` を使う。
    pub async fn reject_fill_fetch(&mut self, fill_request_id: u64) -> Result<()> {
        let data_plane = self.data_plane();
        let mut stream = self.handle.open_send_stream().await?;
        let stream_id = DataStreamId(stream.stream_id());
        if let Err(e) = data_plane.send_fill_fetch_header(stream_id, fill_request_id) {
            let _ = stream
                .reset(DataStreamResetReason::InternalError.error_code(), None)
                .await;
            return Err(e);
        }
        let buf = FetchHeader {
            request_id: fill_request_id,
        }
        .encode();
        let result = async {
            stream.send_owned(buf).await?;
            stream
                .reset(DataStreamResetReason::InternalError.error_code(), None)
                .await?;
            Ok(())
        }
        .await;
        let _ = data_plane.send_fetch_data_stream_closed(stream_id);
        result
    }

    /// Object を 1 つも含まない FETCH 応答ストリームを開く (publisher 側)
    ///
    /// draft-ietf-moq-transport-23 §3.2.1 (Fetch Object Delivery): 要求 range に Object が
    /// 1 つも無い場合、publisher は uni stream を開いて FETCH_HEADER だけを送り、FIN で閉じる。
    /// FETCH_OK はこの stream を開く前に別途送る (§9.3 (REQUEST_OK)。FETCH_OK は FETCH への
    /// REQUEST_OK の別名である (§1.5))。
    pub async fn send_empty_fetch_response(&mut self, request_id: u64) -> Result<()> {
        let data_plane = self.data_plane();
        self.finish_driver_work().await?;
        let mut stream = self.handle.open_send_stream().await?;
        let stream_id = DataStreamId(stream.stream_id());

        // Session に FETCH 応答 stream の open を通知し、台帳に登録する
        data_plane.send_fetch_header(stream_id, request_id)?;
        self.idle_driver()
            .outgoing_fetch_streams
            .insert(stream_id.0, request_id);

        let buf = FetchHeader { request_id }.encode();
        stream.send_owned(buf).await?;
        stream.finish().await?;
        data_plane.send_fetch_data_stream_closed(stream_id)?;
        Ok(())
    }
}
