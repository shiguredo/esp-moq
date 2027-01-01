//! peer からの SUBSCRIBE / REQUEST_UPDATE への応答と、セッションイベントの処理

use std::sync::atomic::Ordering;

use shiguredo_moqt::error::{REQUEST_DOES_NOT_EXIST, REQUEST_NOT_SUPPORTED};
use shiguredo_moqt::message::ControlMessage;
use shiguredo_moqt::message::common::TrackNamespace;
use shiguredo_moqt::message_parameter::{
    MessageParameter, MessageParameterValue, MessageParameters, PARAM_SUBSCRIBE_TRACKS_ID,
};
use shiguredo_moqt::session::types::SessionEvent;
use shiguredo_moqt::track_properties::TrackProperties;

use crate::moqt_client::{ClientEvent, IncomingRequest};

use super::state::{AudioPeer, PendingDerivedPublish, SubscribeTracksRequest, VideoPeer};
use super::{
    AUDIO_TRACK_NAME, CATALOG_TRACK_NAME, PublishState, TrackKind, VIDEO_TRACK_NAME,
    video_track_properties,
};

impl PublishState {
    /// 受信した peer 要求へ応答する
    pub(super) async fn handle_request(&mut self, request: IncomingRequest) -> Result<(), String> {
        let request_id = request.request_id;
        let request_kind = match &request.message {
            ControlMessage::Setup(_) => "SETUP",
            ControlMessage::Goaway(_) => "GOAWAY",
            ControlMessage::RequestOk(_) => "REQUEST_OK",
            ControlMessage::RequestError(_) => "REQUEST_ERROR",
            ControlMessage::Subscribe(_) => "SUBSCRIBE",
            ControlMessage::SubscribeOk(_) => "SUBSCRIBE_OK",
            ControlMessage::RequestUpdate(_) => "REQUEST_UPDATE",
            ControlMessage::Publish(_) => "PUBLISH",
            ControlMessage::PublishDone(_) => "PUBLISH_DONE",
            ControlMessage::PublishStateNotify(_) => "PUBLISH_STATE_NOTIFY",
            ControlMessage::Fetch(_) => "FETCH",
            ControlMessage::TrackStatus(_) => "TRACK_STATUS",
            ControlMessage::PublishNamespace(_) => "PUBLISH_NAMESPACE",
            ControlMessage::SubscribeNamespace(_) => "SUBSCRIBE_NAMESPACE",
            ControlMessage::SubscribeTracks(_) => "SUBSCRIBE_TRACKS",
            ControlMessage::Namespace(_) => "NAMESPACE",
            ControlMessage::NamespaceDone(_) => "NAMESPACE_DONE",
            ControlMessage::PublishSkipped(_) => "PUBLISH_SKIPPED",
        };
        match request.message {
            ControlMessage::Subscribe(subscribe) => {
                let new_group_request = subscribe.parameters.new_group_request().is_some();
                if subscribe.track_namespace != self.namespace {
                    tracing::warn!("rejecting SUBSCRIBE for another namespace");
                    self.client
                        .send_request_error(request_id, REQUEST_DOES_NOT_EXIST, "unknown track")
                        .await
                        .map_err(|error| format!("failed to reject a SUBSCRIBE: {error}"))?;
                    return Ok(());
                }
                if subscribe.track_name == CATALOG_TRACK_NAME {
                    let alias = self.allocate_peer_alias()?;
                    self.client
                        .send_subscribe_ok(
                            request_id,
                            alias,
                            MessageParameters::new(),
                            TrackProperties::new(),
                        )
                        .await
                        .map_err(|error| {
                            format!("failed to accept a catalog SUBSCRIBE: {error}")
                        })?;
                    self.send_catalog_to(request_id, alias).await?;
                    tracing::info!(
                        "accepted catalog SUBSCRIBE: request_id={request_id} alias={alias}"
                    );
                    return Ok(());
                }
                if subscribe.track_name == AUDIO_TRACK_NAME {
                    let alias = self.allocate_peer_alias()?;
                    // 音声はキーフレーム要求を持たないため DYNAMIC_GROUPS を告知しない。
                    self.client
                        .send_subscribe_ok(
                            request_id,
                            alias,
                            MessageParameters::new(),
                            TrackProperties::new(),
                        )
                        .await
                        .map_err(|error| format!("failed to accept an audio SUBSCRIBE: {error}"))?;
                    self.audio_peers.push(AudioPeer {
                        request_id,
                        alias,
                        audio_config_sent: false,
                    });
                    tracing::info!(
                        "accepted audio SUBSCRIBE: request_id={request_id} alias={alias}"
                    );
                    return Ok(());
                }
                if subscribe.track_name == VIDEO_TRACK_NAME {
                    let alias = self.allocate_peer_alias()?;
                    self.client
                        .send_subscribe_ok(
                            request_id,
                            alias,
                            MessageParameters::new(),
                            video_track_properties(),
                        )
                        .await
                        .map_err(|error| format!("failed to accept a video SUBSCRIBE: {error}"))?;
                    self.video_peers.push(VideoPeer {
                        request_id,
                        alias,
                        writer: None,
                    });
                    if new_group_request {
                        tracing::info!("NEW_GROUP_REQUEST in SUBSCRIBE: request_id={request_id}");
                        self.force_idr_requested.store(true, Ordering::Release);
                    }
                    tracing::info!(
                        "accepted video SUBSCRIBE: request_id={request_id} alias={alias}"
                    );
                    return Ok(());
                }
                tracing::warn!("rejecting SUBSCRIBE for an unknown track");
                self.client
                    .send_request_error(request_id, REQUEST_DOES_NOT_EXIST, "unknown track")
                    .await
                    .map_err(|error| format!("failed to reject a SUBSCRIBE: {error}"))?;
            }
            ControlMessage::SubscribeTracks(subscribe_tracks) => {
                self.handle_subscribe_tracks(
                    subscribe_tracks.request_id,
                    subscribe_tracks.track_namespace,
                )
                .await?;
            }
            _ => {
                tracing::warn!(
                    "rejecting an unsupported peer request: request_id={request_id} kind={request_kind}"
                );
                let (error_code, reason) = unsupported_request_error();
                self.client
                    .send_request_error(request_id, error_code, reason)
                    .await
                    .map_err(|error| format!("failed to reject a peer request: {error}"))?;
            }
        }
        Ok(())
    }

    /// peer から届いた SUBSCRIBE_TRACKS を受理し、prefix に一致する Track の
    /// 派生 PUBLISH を送る
    ///
    /// draft-ietf-moq-transport-23 §3.6 (Subscribing to Tracks by Prefix) /
    /// §9.17 (SUBSCRIBE_TRACKS): REQUEST_OK のあと、prefix に一致する track ごとに
    /// SUBSCRIBE_TRACKS_ID (0x36) 付きの PUBLISH を新しい bidi stream で送る。
    async fn handle_subscribe_tracks(
        &mut self,
        request_id: u64,
        prefix: TrackNamespace,
    ) -> Result<(), String> {
        // 自分が配信する namespace の先頭と一致しない prefix には配信できる Track が
        // 無いため、REQUEST_ERROR で拒否する
        if !subscribe_tracks_prefix_matches(&self.namespace, &prefix) {
            tracing::warn!("rejecting SUBSCRIBE_TRACKS for another namespace");
            self.client
                .send_request_error(request_id, REQUEST_DOES_NOT_EXIST, "unknown namespace")
                .await
                .map_err(|error| format!("failed to reject a SUBSCRIBE_TRACKS: {error}"))?;
            return Ok(());
        }
        self.client
            .send_request_ok(request_id)
            .await
            .map_err(|error| format!("failed to accept a SUBSCRIBE_TRACKS: {error}"))?;
        tracing::info!(
            "accepted SUBSCRIBE_TRACKS: request_id={request_id} prefix_fields={}",
            prefix.fields().len()
        );
        self.subscribe_tracks_requests.push(SubscribeTracksRequest {
            request_id,
            prefix,
            sent: Vec::new(),
        });
        self.send_subscribe_tracks_publishes(request_id).await
    }

    /// 受理済みの SUBSCRIBE_TRACKS 要求のうち、まだ PUBLISH を送っていない Track へ
    /// SUBSCRIBE_TRACKS_ID 付きの PUBLISH を送る
    ///
    /// draft-ietf-moq-transport-23 §9.5.2 (Updating Namespace Subscriptions): prefix を
    /// 更新しても既存の購読には影響せず、同じ Track へ PUBLISH を二重に送ってはならない。
    async fn send_subscribe_tracks_publishes(&mut self, request_id: u64) -> Result<(), String> {
        let Some(index) = self
            .subscribe_tracks_requests
            .iter()
            .position(|request| request.request_id == request_id)
        else {
            return Ok(());
        };
        for kind in [TrackKind::Video, TrackKind::Audio, TrackKind::Catalog] {
            let (matches_prefix, already_sent) = {
                let request = &self.subscribe_tracks_requests[index];
                (
                    subscribe_tracks_prefix_matches(&self.namespace, &request.prefix),
                    request.sent.contains(&kind),
                )
            };
            if !matches_prefix || already_sent {
                continue;
            }
            // draft-ietf-moq-transport-23 §9.5.2 (Updating Namespace Subscriptions):
            // 同じ SUBSCRIBE_TRACKS から同じ Track を二重に PUBLISH してはならない。
            // 送信を試みた時点で記録し、失敗しても prefix 更新で再送しない
            self.subscribe_tracks_requests[index].sent.push(kind);
            match self.send_subscribe_tracks_publish(request_id, kind).await {
                Ok(()) => {}
                Err(error) => {
                    // 1 Track の PUBLISH が拒否されても、他の Track の PUBLISH と
                    // 既存の配信は継続する。PUBLISH_SKIPPED は PUBLISH 自体を送出
                    // できなかった場合に送るものであり、ここでは送らない
                    tracing::warn!(
                        "failed to send a derived PUBLISH: subscribe_tracks_request_id={request_id} kind={kind:?} error={error}"
                    );
                }
            }
        }
        Ok(())
    }

    /// 1 つの SUBSCRIBE_TRACKS 要求へ、指定した Track の派生 PUBLISH を送る
    ///
    /// PUBLISH_OK は待たず、送信だけを行う。ここで 1 件ずつ待つと、その間に届く
    /// REQUEST_UPDATE を処理できず、relay の CONTROL_MESSAGE_TIMEOUT (0x11) を招く。
    /// 受理は `RequestOkReceived`、拒否は `RequestErrorReceived` で処理する。
    async fn send_subscribe_tracks_publish(
        &mut self,
        subscribe_tracks_request_id: u64,
        kind: TrackKind,
    ) -> Result<(), String> {
        let (name, properties) = match kind {
            TrackKind::Video => (VIDEO_TRACK_NAME, video_track_properties()),
            TrackKind::Audio => (AUDIO_TRACK_NAME, TrackProperties::new()),
            TrackKind::Catalog => (CATALOG_TRACK_NAME, TrackProperties::new()),
        };
        let alias = self.allocate_peer_alias()?;
        let parameters = subscribe_tracks_publish_parameters(subscribe_tracks_request_id);
        let request_id = self
            .client
            .send_publish_with_parameters(
                self.namespace.clone(),
                name.to_vec(),
                alias,
                parameters,
                properties,
            )
            .await
            .map_err(|error| format!("failed to send a derived PUBLISH: {error}"))?;
        self.pending_derived_publishes.push(PendingDerivedPublish {
            subscribe_tracks_request_id,
            request_id,
            kind,
            alias,
        });
        tracing::info!(
            "sent a derived PUBLISH (waiting for acceptance): subscribe_tracks_request_id={subscribe_tracks_request_id} request_id={request_id} alias={alias} kind={kind:?}"
        );
        Ok(())
    }

    /// 派生 PUBLISH が受理されたら、対応する購読を送信先へ登録する
    ///
    /// 受理前に登録すると、relay が PUBLISH を拒否した場合に送信先が残る。
    /// そのため `RequestOkReceived` を待ってから登録する。
    async fn accept_derived_publish(&mut self, request_id: u64) -> Result<(), String> {
        let Some(index) = self
            .pending_derived_publishes
            .iter()
            .position(|pending| pending.request_id == request_id)
        else {
            return Ok(());
        };
        let pending = self.pending_derived_publishes.remove(index);
        match pending.kind {
            TrackKind::Video => self.video_peers.push(VideoPeer {
                request_id,
                alias: pending.alias,
                writer: None,
            }),
            TrackKind::Audio => self.audio_peers.push(AudioPeer {
                request_id,
                alias: pending.alias,
                audio_config_sent: false,
            }),
            TrackKind::Catalog => {
                // 確立した購読へ現在のカタログをすぐ送る。カタログを更新する経路を
                // 追加するときは、この購読へも送る必要がある
                self.send_catalog_to(request_id, pending.alias).await?;
            }
        }
        tracing::info!(
            "derived PUBLISH accepted: subscribe_tracks_request_id={} request_id={request_id} alias={} kind={:?}",
            pending.subscribe_tracks_request_id,
            pending.alias,
            pending.kind
        );
        Ok(())
    }

    /// peer から届いた通知と要求を 1 つ処理する
    ///
    /// セッションが終了した場合は `false` を返す。
    pub async fn handle_event(&mut self, event: ClientEvent) -> Result<bool, String> {
        match event {
            ClientEvent::Request(request) => {
                self.handle_request(request).await?;
                Ok(true)
            }
            ClientEvent::RequestUpdate(update) => {
                if update.parameters.new_group_request().is_some() {
                    tracing::info!(
                        "NEW_GROUP_REQUEST in REQUEST_UPDATE: request_id={}",
                        update.request_id
                    );
                    self.force_idr_requested.store(true, Ordering::Release);
                }
                self.client
                    .send_request_ok(update.request_id)
                    .await
                    .map_err(|error| format!("failed to acknowledge REQUEST_UPDATE: {error}"))?;
                Ok(true)
            }
            ClientEvent::Session(SessionEvent::CloseSession(error)) => {
                tracing::warn!("MOQT session closed locally: code={:#x}", error.code);
                Ok(false)
            }
            ClientEvent::Session(SessionEvent::PeerClosed(error)) => {
                tracing::warn!("MOQT session closed by peer: code={:#x}", error.code);
                Ok(false)
            }
            ClientEvent::Session(SessionEvent::GoawayReceived { timeout, .. }) => {
                tracing::warn!("MOQT GOAWAY received: timeout_ms={timeout}");
                Ok(true)
            }
            ClientEvent::Session(SessionEvent::SubscribeTracksUpdated {
                request_id,
                track_namespace,
                ..
            }) => {
                // prefix の更新を記録し、新たに prefix に一致した Track へだけ
                // 派生 PUBLISH を送る (§9.5.2)
                if let Some(request) = self
                    .subscribe_tracks_requests
                    .iter_mut()
                    .find(|request| request.request_id == request_id)
                {
                    request.prefix = track_namespace;
                }
                self.send_subscribe_tracks_publishes(request_id).await?;
                Ok(true)
            }
            ClientEvent::Session(SessionEvent::SubscribeTracksTerminated { request_id }) => {
                // SUBSCRIBE_TRACKS のキャンセルは既存の購読に影響しない (§9.5.2)。
                // 確立済みの派生 PUBLISH は維持し、要求の記録だけを破棄する
                self.subscribe_tracks_requests
                    .retain(|request| request.request_id != request_id);
                Ok(true)
            }
            ClientEvent::Session(SessionEvent::RequestOkReceived { request_id, .. }) => {
                // SUBSCRIBE_TRACKS の結果として送った派生 PUBLISH の受理。
                // 初期 PUBLISH の受理も届くが、pending に無ければ何もしない
                self.accept_derived_publish(request_id).await?;
                Ok(true)
            }
            ClientEvent::Session(SessionEvent::RequestErrorReceived {
                request_id,
                error_code,
                reason,
                ..
            }) => {
                if let Some(index) = self
                    .pending_derived_publishes
                    .iter()
                    .position(|pending| pending.request_id == request_id)
                {
                    let pending = self.pending_derived_publishes.remove(index);
                    tracing::warn!(
                        "derived PUBLISH rejected: subscribe_tracks_request_id={} request_id={request_id} alias={} kind={:?} error_code={error_code} reason={}",
                        pending.subscribe_tracks_request_id,
                        pending.alias,
                        pending.kind,
                        crate::sanitize_for_log(reason.as_str())
                    );
                }
                Ok(true)
            }
            ClientEvent::Session(SessionEvent::OpenFillFetchStream {
                request_id,
                subscription_request_id,
                start,
                end,
                group_order,
                has_range_filters,
            }) => {
                // 現状の publisher は fill range の履歴を持たないため、fill fetch stream を
                // 開いて FETCH_HEADER の直後で reset する。draft-ietf-moq-transport-23
                // §3.4.1 (Opening and Closing Fill Fetch Streams) は、fill 失敗時に
                // fill fetch stream を開いて直ちに reset することを MUST としている。
                // イベントを捨てると subscriber が fill の完了も失敗も観測できず、
                // タイムアウトまで待ち続ける。
                let track_name = self
                    .client
                    .subscription_track_name(subscription_request_id)
                    .map(|name| String::from_utf8_lossy(&name).into_owned());
                tracing::warn!(
                    "rejecting fill fetch stream: request_id={request_id} subscription_request_id={subscription_request_id} track={track_name:?} start_group={} start_object={} end_group={} end_object={} group_order={group_order} has_range_filters={has_range_filters}",
                    start.group_id,
                    start.object_id,
                    end.group_id,
                    end.object_id,
                );
                self.client
                    .reject_fill_fetch(request_id)
                    .await
                    .map_err(|error| format!("failed to reject a fill fetch stream: {error}"))?;
                Ok(true)
            }
            ClientEvent::Session(_) => Ok(true),
        }
    }
}

/// 未対応の peer 要求に返す REQUEST_ERROR のコードと理由
///
/// draft-ietf-moq-transport-23 §1.6 (Modularity) / §12.3 (REQUEST_ERROR):
/// limited endpoint は未対応メッセージに NOT_SUPPORTED を返す SHOULD。
fn unsupported_request_error() -> (u64, &'static str) {
    (REQUEST_NOT_SUPPORTED, "unsupported request")
}

/// SUBSCRIBE_TRACKS の Track Namespace Prefix が配信する namespace に一致するか
///
/// draft-ietf-moq-transport-23 §2.4.2 (Namespace Prefix Matching): 要求の prefix の
/// すべてのフィールドが namespace の先頭と等しいときに一致する。空の prefix は
/// すべての namespace に一致する。
fn subscribe_tracks_prefix_matches(namespace: &TrackNamespace, prefix: &TrackNamespace) -> bool {
    namespace.fields().starts_with(prefix.fields())
}

/// SUBSCRIBE_TRACKS の結果として送る PUBLISH に載せるパラメータを作る
///
/// draft-ietf-moq-transport-23 §9.19.21 (SUBSCRIBE_TRACKS_ID Parameter): 値は元の
/// SUBSCRIBE_TRACKS の Request ID である。PUBLISH に載せる他の初期購読パラメータは
/// Session が受信 SUBSCRIBE_TRACKS の累積パラメータから補う。
fn subscribe_tracks_publish_parameters(subscribe_tracks_request_id: u64) -> MessageParameters {
    let mut parameters = MessageParameters::new();
    parameters.push(MessageParameter {
        param_type: PARAM_SUBSCRIBE_TRACKS_ID,
        value: MessageParameterValue::VarInt(subscribe_tracks_request_id),
    });
    parameters
}

#[cfg(test)]
mod tests {
    use super::*;
    use shiguredo_moqt::parameter::SetupOptions;
    use shiguredo_moqt::session::core::Session;
    use shiguredo_moqt::session::types::{SessionEvent, SessionState, Transport as MoqtTransport};

    /// テスト用の Track Namespace をフィールド文字列から作る
    fn namespace(fields: &[&str]) -> TrackNamespace {
        TrackNamespace::new(
            fields
                .iter()
                .map(|field| field.as_bytes().to_vec())
                .collect(),
        )
        .expect("テストフィクスチャの namespace が正しいこと")
    }

    /// SETUP を交換して確立済みにした client / server の Session を作る
    fn established_sessions() -> (Session, Session) {
        let mut client = Session::new_client(MoqtTransport::Quic, SetupOptions::new())
            .expect("テストフィクスチャの前提条件を満たす");
        let mut server = Session::new_server(MoqtTransport::Quic, SetupOptions::new())
            .expect("テストフィクスチャの前提条件を満たす");
        let client_setup = take_send_control(&mut client);
        let server_setup = take_send_control(&mut server);
        server
            .recv_control(client_setup)
            .expect("テストフィクスチャの前提条件を満たす");
        client
            .recv_control(server_setup)
            .expect("テストフィクスチャの前提条件を満たす");
        assert_eq!(
            client.state(),
            SessionState::Established,
            "client の Session が確立済みであること"
        );
        assert_eq!(
            server.state(),
            SessionState::Established,
            "server の Session が確立済みであること"
        );
        (client, server)
    }

    /// 最初の SendControl イベント (SETUP) を取り出す
    fn take_send_control(session: &mut Session) -> ControlMessage {
        while let Some(event) = session.poll_event() {
            if let SessionEvent::SendControl(message) = event {
                return message;
            }
        }
        panic!("SendControl イベントが期待されたが発行されなかった");
    }

    /// 最初の SendRequest イベント (新しい bidi stream の開始メッセージ) を取り出す
    fn take_send_request(session: &mut Session) -> ControlMessage {
        while let Some(event) = session.poll_event() {
            if let SessionEvent::SendRequest { message, .. } = event {
                return message;
            }
        }
        panic!("SendRequest イベントが期待されたが発行されなかった");
    }

    /// SUBSCRIBE_TRACKS の prefix は namespace の先頭と一致するときだけ一致すること
    ///
    /// draft-ietf-moq-transport-23 §2.4.2 (Namespace Prefix Matching)
    #[test]
    fn subscribe_tracks_prefix_matches_only_a_namespace_prefix() {
        let full = namespace(&["tab5", "demo"]);
        assert!(
            subscribe_tracks_prefix_matches(&full, &full),
            "同じ namespace は一致すること"
        );
        assert!(
            subscribe_tracks_prefix_matches(&full, &namespace(&["tab5"])),
            "namespace の先頭は一致すること"
        );
        assert!(
            subscribe_tracks_prefix_matches(&full, &namespace(&[])),
            "空の prefix はすべての namespace に一致すること"
        );
        assert!(
            !subscribe_tracks_prefix_matches(&full, &namespace(&["tab5", "other"])),
            "フィールドが異なる prefix は一致しないこと"
        );
        assert!(
            !subscribe_tracks_prefix_matches(&full, &namespace(&["tab5", "demo", "child"])),
            "namespace より長い prefix は一致しないこと"
        );
    }

    /// SUBSCRIBE_TRACKS_ID は元の SUBSCRIBE_TRACKS の Request ID を VarInt で運ぶこと
    ///
    /// draft-ietf-moq-transport-23 §9.19.21 (SUBSCRIBE_TRACKS_ID Parameter)
    #[test]
    fn subscribe_tracks_publish_parameters_carry_the_request_id() {
        let parameters = subscribe_tracks_publish_parameters(0x1234);
        assert_eq!(parameters.len(), 1, "SUBSCRIBE_TRACKS_ID だけを載せること");
        assert_eq!(
            parameters.subscribe_tracks_id(),
            Some(0x1234),
            "SUBSCRIBE_TRACKS の Request ID が値になること"
        );
    }

    /// 派生 PUBLISH が SUBSCRIBE_TRACKS_ID を運び、Session が受理すること
    ///
    /// draft-ietf-moq-transport-23 §3.6 (Subscribing to Tracks by Prefix) /
    /// §9.17 (SUBSCRIBE_TRACKS) / §9.19.21 (SUBSCRIBE_TRACKS_ID Parameter):
    /// publisher は SUBSCRIBE_TRACKS の REQUEST_OK のあと、prefix に一致する track ごとに
    /// SUBSCRIBE_TRACKS_ID 付きの PUBLISH を送る。PublishState が呼ぶ Session API の
    /// 組み合わせと、そのときに PUBLISH へ載るパラメータを固定する。
    #[test]
    fn derived_publish_from_subscribe_tracks_carries_subscribe_tracks_id() {
        let (mut client, mut server) = established_sessions();
        let prefix = namespace(&["tab5", "demo"]);
        let subscribe_tracks_request_id = client
            .send_subscribe_tracks(prefix.clone(), MessageParameters::new())
            .expect("SUBSCRIBE_TRACKS を送れること");
        let subscribe_tracks = take_send_request(&mut client);
        assert!(
            matches!(subscribe_tracks, ControlMessage::SubscribeTracks(_)),
            "最初の要求が SUBSCRIBE_TRACKS であること"
        );
        server
            .recv_request(subscribe_tracks)
            .expect("SUBSCRIBE_TRACKS を受理できること");

        // PublishState は ClientEvent::Request として受け取った要求の Request ID で応答する。
        // Session が発行する SubscribeTracksReceived の Request ID と一致することを確かめる
        let received_request_id = loop {
            match server.poll_event() {
                Some(SessionEvent::SubscribeTracksReceived { request_id, .. }) => break request_id,
                Some(_) => {}
                None => panic!("SubscribeTracksReceived が発行されること"),
            }
        };
        assert_eq!(
            received_request_id, subscribe_tracks_request_id,
            "受信した SUBSCRIBE_TRACKS の Request ID が送信側と一致すること"
        );
        server
            .send_request_ok(
                received_request_id,
                MessageParameters::new(),
                TrackProperties::new(),
            )
            .expect("SUBSCRIBE_TRACKS に REQUEST_OK を返せること");
        let publish_request_id = server
            .send_publish(
                prefix.clone(),
                b"video".to_vec(),
                7,
                subscribe_tracks_publish_parameters(received_request_id),
                TrackProperties::new(),
            )
            .expect("SUBSCRIBE_TRACKS の結果として PUBLISH を送れること");
        let publish = loop {
            match server.poll_event() {
                Some(SessionEvent::SendRequest {
                    request_id,
                    message,
                }) if request_id == publish_request_id => break message,
                Some(_) => {}
                None => panic!("派生 PUBLISH の SendRequest が発行されること"),
            }
        };
        let ControlMessage::Publish(publish) = publish else {
            panic!("送信されたメッセージが PUBLISH であること");
        };
        assert_eq!(
            publish.parameters.subscribe_tracks_id(),
            Some(received_request_id),
            "PUBLISH が元の SUBSCRIBE_TRACKS の Request ID を SUBSCRIBE_TRACKS_ID に載せること"
        );
        assert_eq!(
            publish.track_namespace, prefix,
            "PUBLISH の Track Namespace が配信する namespace であること"
        );
        assert_eq!(
            publish.track_name,
            b"video".to_vec(),
            "PUBLISH の Track Name が映像トラックであること"
        );
    }

    /// 未対応の peer 要求には NOT_SUPPORTED を返すこと
    ///
    /// draft-ietf-moq-transport-23 §1.6 (Modularity) / §12.3 (REQUEST_ERROR):
    /// limited endpoint は未対応メッセージに NOT_SUPPORTED を返す SHOULD。
    #[test]
    fn unsupported_request_error_uses_not_supported() {
        let (error_code, reason) = unsupported_request_error();
        assert_eq!(
            error_code, REQUEST_NOT_SUPPORTED,
            "未対応の要求には NOT_SUPPORTED を返すこと"
        );
        assert_eq!(reason, "unsupported request", "理由を固定すること");
    }
}
