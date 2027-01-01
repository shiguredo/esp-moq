//! MOQT の 1 Group を 1 本の Subgroup Stream に書く最小のライター

use bytes::Bytes;

use crate::moqt_client::{DataPlaneHandle, ObjectFilterOutcome};
use crate::transport;
use shiguredo_moqt::loc::LocProperties;
use shiguredo_moqt::message::common::Location;
use shiguredo_moqt::session::types::{DataStreamId, RequestStreamEnd};
use shiguredo_moqt::stream::subgroup::{SubgroupHeader, SubgroupIdMode, SubgroupObject};
use shiguredo_moqt::stream::subgroup_encoder::SubgroupWriteState;

/// 1 Group の Object を 1 本の Subgroup Stream へ順に書く
pub struct SubgroupWriter {
    /// ワイヤへ書く送信ストリーム
    stream: transport::SendStream,
    /// Session に stream の開設と終了を伝えるハンドル
    data_plane: DataPlaneHandle,
    /// このストリームの Data Stream ID
    stream_id: DataStreamId,
    /// 送信先の Track Alias
    track_alias: u64,
    /// このストリームが運ぶ Group ID
    group_id: u64,
    /// SUBGROUP_HEADER に載せる Publisher Priority
    publisher_priority: u8,
    /// Object Property を載せるか
    has_properties: bool,
    /// Object ID とヘッダ送信状態の追跡
    state: SubgroupWriteState,
}

impl SubgroupWriter {
    /// Group の最初の Object を送る前に Subgroup Stream を開いて Session に登録する
    #[expect(
        clippy::too_many_arguments,
        reason = "Subgroup Stream を開くのに必要な送信先と属性をそのまま受け取るため"
    )]
    pub async fn new(
        handle: &transport::StreamHandle,
        data_plane: &DataPlaneHandle,
        request_id: u64,
        track_alias: u64,
        group_id: u64,
        publisher_priority: u8,
        has_properties: bool,
        start_location: Option<Location>,
    ) -> Result<Self, String> {
        let stream = handle
            .open_send_stream()
            .await
            .map_err(|error| format!("failed to open a subgroup stream: {error}"))?;
        let stream_id = DataStreamId(stream.stream_id());
        let writer = Self {
            stream,
            data_plane: data_plane.clone(),
            stream_id,
            track_alias,
            group_id,
            publisher_priority,
            has_properties,
            state: SubgroupWriteState::new(group_id, 0, start_location),
        };
        // SUBGROUP_HEADER のワイヤ送信は最初の Object のフィルタ通過後に遅延する。
        // Session には先にストリームを登録するため、first_object は仮に false で伝える。
        let header = writer.build_header(false);
        data_plane
            .send_subgroup_header(stream_id, request_id, &header)
            .map_err(|error| format!("failed to register a subgroup stream: {error}"))?;
        Ok(writer)
    }

    /// 現在の状態から SUBGROUP_HEADER を組み立てる
    fn build_header(&self, first_object: bool) -> SubgroupHeader {
        SubgroupHeader {
            track_alias: self.track_alias,
            group_id: self.group_id,
            subgroup_id: SubgroupIdMode::Zero,
            publisher_priority: Some(self.publisher_priority),
            has_properties: self.has_properties,
            end_of_group: false,
            first_object,
        }
    }

    /// LOC のプロパティと payload を 1 つの Object として書く
    pub async fn write_object(
        &mut self,
        payload: &[u8],
        properties: &LocProperties,
    ) -> Result<ObjectFilterOutcome, String> {
        self.write_object_bytes(Bytes::copy_from_slice(payload), properties)
            .await
    }

    /// 所有 `Bytes` の LOC プロパティと payload を 1 つの Object として書く
    ///
    /// payload をコピーせずに送るため、呼び出し側がすでに `Bytes` を持っている
    /// 場合はこちらを使う。
    pub async fn write_object_bytes(
        &mut self,
        payload: Bytes,
        properties: &LocProperties,
    ) -> Result<ObjectFilterOutcome, String> {
        let properties_data = if self.has_properties {
            Some(
                properties
                    .encode()
                    .map_err(|error| format!("failed to encode LOC properties: {error}"))?,
            )
        } else {
            None
        };
        self.write_object_encoded_bytes(payload, properties_data.as_deref())
            .await
    }

    /// 事前にエンコードした LOC プロパティと payload を 1 つの Object として書く
    ///
    /// 同じ Object を複数の送信先へ書くとき、送信先ごとにプロパティを再エンコードしない
    /// よう、呼び出し側が 1 回だけエンコードした結果を渡す。`has_properties` が false の
    /// writer には `None` を渡す。
    ///
    /// # Errors
    ///
    /// プロパティの有無と writer の設定が一致しない場合、および Object のエンコードに失敗した
    /// 場合はエラー文字列を返す。
    pub async fn write_object_encoded(
        &mut self,
        payload: &[u8],
        properties_data: Option<&[u8]>,
    ) -> Result<ObjectFilterOutcome, String> {
        self.write_object_encoded_bytes(Bytes::copy_from_slice(payload), properties_data)
            .await
    }

    /// 事前にエンコードした LOC プロパティと所有 `Bytes` の payload を 1 つの Object として書く
    ///
    /// Object のヘッダーと payload を連結せずに tobi-quic へ渡す。同じ payload を
    /// 複数の送信先へ書く場合、`Bytes` の clone は確保を共有するため payload は
    /// 1 回もコピーされない。
    pub async fn write_object_encoded_bytes(
        &mut self,
        payload: Bytes,
        properties_data: Option<&[u8]>,
    ) -> Result<ObjectFilterOutcome, String> {
        if self.has_properties != properties_data.is_some() {
            return Err(
                "the subgroup writer properties setting and the encoded properties differ"
                    .to_owned(),
            );
        }
        let object_id = self.state.current_object_id();

        let outcome = self
            .data_plane
            .send_subgroup_object(self.stream_id, object_id, properties_data)
            .map_err(|error| format!("failed to evaluate the subscription filter: {error}"))?;
        if outcome == ObjectFilterOutcome::Skip {
            self.state
                .on_skip()
                .map_err(|error| format!("failed to advance a skipped object: {error}"))?;
            return Ok(outcome);
        }

        let object_id_delta = self.state.current_object_id_delta();
        if let Some(first_object) = self
            .state
            .on_pass()
            .map_err(|error| format!("failed to advance a subgroup object: {error}"))?
        {
            // 最初の Object を送るときにだけ SUBGROUP_HEADER をワイヤへ出す
            let header = self.build_header(first_object);
            self.stream
                .send_owned(header.encode())
                .await
                .map_err(|error| format!("failed to send SUBGROUP_HEADER: {error}"))?;
        }

        let object = SubgroupObject {
            object_id_delta,
            payload_length: payload.len() as u64,
            status: None,
        };
        // Object のヘッダーだけをエンコードし、payload は別の `Bytes` として渡す。
        // 連結したバッファを作らないため、大きな映像 payload のコピーが発生しない。
        let mut header = Vec::with_capacity(properties_data.map_or(0, <[u8]>::len) + 32);
        object
            .encode(self.has_properties, properties_data, &mut header)
            .map_err(|error| format!("failed to encode SUBGROUP_OBJECT: {error}"))?;
        let chunks = [Bytes::from(header), payload];
        self.stream
            .send_owned_chunks(&chunks)
            .await
            .map_err(|error| format!("failed to send SUBGROUP_OBJECT: {error}"))?;
        Ok(outcome)
    }

    /// この Group を FIN または RESET で終端する
    pub async fn finish(mut self, current_start_location: Option<Location>) -> Result<(), String> {
        let termination = self.state.termination(current_start_location);
        if let Some(error_code) = termination.reset_error_code() {
            self.stream
                .reset(error_code, None)
                .await
                .map_err(|error| format!("failed to reset a subgroup stream: {error}"))?;
            self.data_plane
                .send_data_stream_closed(
                    self.stream_id,
                    RequestStreamEnd::Reset {
                        error_code: Some(error_code),
                        reliable_size: None,
                    },
                )
                .map_err(|error| format!("failed to notify a reset stream: {error}"))?;
        } else {
            self.stream
                .finish()
                .await
                .map_err(|error| format!("failed to finish a subgroup stream: {error}"))?;
            self.data_plane
                .send_data_stream_closed(self.stream_id, RequestStreamEnd::Fin)
                .map_err(|error| format!("failed to notify a finished stream: {error}"))?;
        }
        Ok(())
    }
}
