//! PUBLISH / SUBSCRIBE / FETCH / REQUEST_UPDATE / GOAWAY の送信 API

use std::time::Duration;

use shiguredo_moqt::session::types::{NamespaceRequestState, SubscriptionState};
use shiguredo_moqt::{
    message::ReasonPhrase, message::common::TrackNamespace, message_parameter::AuthorizationToken,
    message_parameter::MessageParameter, message_parameter::MessageParameterValue,
    message_parameter::MessageParameters, message_parameter::PARAM_AUTHORIZATION_TOKEN,
    message_parameter::PARAM_SUBSCRIBER_PRIORITY, session::types::SessionState,
    track_properties::TrackProperties,
};

use crate::error::{Result, TransportError, normalize_request_error_code};

use super::client::MoqtClient;
use super::driver::lock_session;
use super::event::SubscribeResult;

/// デフォルトの Subscriber Priority
pub(super) const DEFAULT_SUBSCRIBER_PRIORITY: u8 = 128;

/// SUBSCRIBER_PRIORITY が未指定なら既定値を追加する
///
/// draft-ietf-moq-transport-23 §9.19.7 (SUBSCRIBER PRIORITY Parameter)。呼び出し側が
/// 明示した値を上書きせず、重複したパラメータも追加しない。
pub(super) fn with_default_subscriber_priority(
    mut parameters: MessageParameters,
) -> MessageParameters {
    if !parameters
        .as_slice()
        .iter()
        .any(|parameter| parameter.param_type == PARAM_SUBSCRIBER_PRIORITY)
    {
        parameters.push(MessageParameter {
            param_type: PARAM_SUBSCRIBER_PRIORITY,
            value: MessageParameterValue::Uint8(DEFAULT_SUBSCRIBER_PRIORITY),
        });
    }
    parameters
}

/// Token 構造を AUTHORIZATION_TOKEN (0x03) のメッセージパラメータへ変換する (変換の 2 段目)
///
/// Token 構造の組み立ては [`AuthorizationToken::cat_use_value`] が行う (1 段目)。
/// SETUP の AUTHORIZATION_TOKEN は option、メッセージのそれはパラメータであり、
/// 2 段目は共有できない。
fn authorization_parameter(token: &AuthorizationToken) -> MessageParameter {
    MessageParameter {
        param_type: PARAM_AUTHORIZATION_TOKEN,
        value: MessageParameterValue::AuthorizationToken(token.clone()),
    }
}

/// 受け取ったパラメータに、渡された C4M 認可トークンを AUTHORIZATION_TOKEN (0x03)
/// として追加したパラメータを返す
///
/// draft-ietf-moq-msf-02 §11.5.3 (Presenting Authorization): track に紐づくトークンは、
/// その track に関係する AUTHORIZATION TOKEN パラメータを受け付けるすべての制御
/// メッセージ (subscriber は SUBSCRIBE / SUBSCRIBE_NAMESPACE / FETCH / REQUEST_UPDATE)
/// へ MUST 付与する。
/// SETUP に載せていても免除されない。
///
/// 本 client (`MoqtClient`) は catalog を解析しないため、送信時点で track とトークンの
/// 対応を決められない (end subscriber は catalog を解析して認可要件を知る。
/// draft-ietf-moq-msf-02 §11.5.1 (Authorization)。authInfo の解釈は §5.2.42、
/// URI fragment からのトークン配送は §5.2.43)。C4M の `moqt` クレームでアクションごとに
/// 選別すると、クレームをデコードできないトークンや対象のアクションを認可しないトークンが
/// 落ちて MUST の付与漏れになるため、保持しているトークンをすべて載せる。
///
/// 複数のトークンを提示したときに relay がどう評価するかは一次資料に規定が無く実装依存で
/// ある。draft-ietf-moq-c4m-02 §8.2.1 (CAT Token Type) は relay にトークン検証を課し、
/// 検証に失敗した場合は接続またはアクションの拒否を MUST とするため、track に紐づかないトークンを
/// 載せると制御メッセージが拒否されうる。あわせて draft-ietf-moq-transport-23 §8.9
/// (Authorization Token Compression) の MUST (整形だが内容が不正なトークンを含むメッセージは
/// MALFORMED_AUTH_TOKEN で拒否) の対象にもなりうる。付与漏れ
/// (draft-ietf-moq-msf-02 §11.5.3 の MUST) を避ける側に倒す。
///
/// PUBLISH (`publish_track`) / PUBLISH_NAMESPACE (`publish_namespace`) /
/// SUBSCRIBE (`subscribe_track_inner`) / SUBSCRIBE_NAMESPACE (`subscribe_namespace`) /
/// SUBSCRIBE_TRACKS (`subscribe_tracks`) / FETCH (`fetch`) /
/// REQUEST_UPDATE (`send_request_update`) は本関数の単一経路でトークンを付与する。
/// 送信経路を追加するときも本関数を通すこと。なお SETUP は `establish_*` の `cat_tokens`
/// 引数から `shiguredo_moqt::parameter::build_client_setup_options` が option として組み立てる別経路である。
pub(super) fn with_auth_parameters(
    mut parameters: MessageParameters,
    tokens: &[AuthorizationToken],
) -> MessageParameters {
    for token in tokens {
        parameters.push(authorization_parameter(token));
    }
    parameters
}

impl MoqtClient {
    /// PUBLISH を発行し、REQUEST_OK または REQUEST_ERROR が返るまで待つ (publisher 側)
    ///
    /// `track_properties` は PUBLISH に載せる Track Properties である
    /// (draft-ietf-moq-transport-23 §9.8 (PUBLISH) / §8.4 (Track and Object Properties))。
    /// 不要な場合は空を渡す。
    pub async fn publish_track(
        &mut self,
        namespace: TrackNamespace,
        track_name: Vec<u8>,
        track_alias: u64,
        track_properties: TrackProperties,
    ) -> Result<u64> {
        self.publish_track_with_parameters(
            namespace,
            track_name,
            track_alias,
            MessageParameters::new(),
            track_properties,
        )
        .await
    }

    /// メッセージパラメータを指定して PUBLISH を送り、応答を待たずに Request ID を返す
    ///
    /// SUBSCRIBE_TRACKS の結果として複数の Track へ PUBLISH を送るとき、1 件ずつ
    /// REQUEST_OK を待つと、その間の REQUEST_UPDATE を処理できず、relay の
    /// CONTROL_MESSAGE_TIMEOUT を招く。送信だけを行い、受理は
    /// `SessionEvent::RequestOkReceived`、拒否は `SessionEvent::RequestErrorReceived`
    /// で観測する。
    pub async fn send_publish_with_parameters(
        &mut self,
        namespace: TrackNamespace,
        track_name: Vec<u8>,
        track_alias: u64,
        parameters: MessageParameters,
        track_properties: TrackProperties,
    ) -> Result<u64> {
        let request_id = {
            let mut session = lock_session(&self.session);
            session
                .send_publish(
                    namespace,
                    track_name,
                    track_alias,
                    with_auth_parameters(parameters, &self.auth_tokens),
                    track_properties,
                )
                .map_err(|e| TransportError::Internal(format!("send_publish: {e}")))?
        };
        self.drain_events().await?;
        tracing::info!(
            "Sent PUBLISH (request_id={}, alias={})",
            request_id,
            track_alias
        );
        Ok(request_id)
    }

    /// メッセージパラメータを指定して PUBLISH を発行し、REQUEST_OK または
    /// REQUEST_ERROR が返るまで待つ (publisher 側)
    ///
    /// SUBSCRIBE_TRACKS の結果として PUBLISH を送るときは、受信した
    /// SUBSCRIBE_TRACKS の Request ID を `SUBSCRIBE_TRACKS_ID` (0x36) に載せる
    /// (draft-ietf-moq-transport-23 §9.19.21 (SUBSCRIBE_TRACKS_ID Parameter))。
    /// 載せるのは呼び出し側の責務であり、`MoqtClient` は受け取ったパラメータに
    /// C4M の AUTHORIZATION_TOKEN だけを追加する。
    pub async fn publish_track_with_parameters(
        &mut self,
        namespace: TrackNamespace,
        track_name: Vec<u8>,
        track_alias: u64,
        parameters: MessageParameters,
        track_properties: TrackProperties,
    ) -> Result<u64> {
        let request_id = self
            .send_publish_with_parameters(
                namespace,
                track_name,
                track_alias,
                parameters,
                track_properties,
            )
            .await?;
        self.wait_subscription_resolved(request_id).await?;
        Ok(request_id)
    }

    /// PUBLISH_DONE を送信する (publisher 側)
    /// (draft-ietf-moq-transport-23 §9.9 (PUBLISH_DONE))
    pub async fn send_publish_done(
        &mut self,
        request_id: u64,
        status_code: u64,
        reason: &str,
    ) -> Result<()> {
        let reason = ReasonPhrase::new(reason)?;
        let stream_count = {
            let session = lock_session(&self.session);
            session
                .subscription(request_id)
                .map(|sub| sub.stream_counts.published_count)
                .ok_or_else(|| {
                    TransportError::Internal(format!("subscription not found: {request_id}"))
                })?
        };
        {
            let mut session = lock_session(&self.session);
            session
                .send_publish_done(request_id, status_code, stream_count, reason)
                .map_err(|e| TransportError::Internal(format!("send_publish_done: {e}")))?;
        }
        self.drain_events().await?;
        // bidi 送信側の後始末は不要である。PUBLISH_DONE は subscription の最終メッセージであり、
        // 直前の drain_events が SendOnStream { fin: true } を処理する時点で送信半は FIN 済みで
        // 台帳 (bidi_sends) から外れている。ここで取り出しても常に None になる。
        tracing::info!("Sent PUBLISH_DONE (request_id={request_id}, stream_count={stream_count})");
        Ok(())
    }

    /// トラックを SUBSCRIBE する (subscriber 側)
    ///
    /// Location Filter を指定しないため、購読の確立後に配られる Object と、relay が
    /// 保持している Object の双方が届きうる (draft-ietf-moq-transport-23 §3.3.1 (Location Filters))。
    pub async fn subscribe_track(
        &mut self,
        namespace: TrackNamespace,
        track_name: Vec<u8>,
    ) -> Result<SubscribeResult> {
        self.subscribe_track_inner(namespace, track_name, MessageParameters::new())
            .await
    }

    /// メッセージパラメータを指定してトラックを SUBSCRIBE する (subscriber 側)
    ///
    /// LOCATION_FILTER や FILL_PARAMETERS (draft-ietf-moq-transport-23 §9.19.15) のように
    /// 呼び出し側が組み立てたパラメータをそのまま渡す。`MoqtClient` は C4M の
    /// AUTHORIZATION_TOKEN と既定の SUBSCRIBER_PRIORITY を追加する。
    pub async fn subscribe_track_with_parameters(
        &mut self,
        namespace: TrackNamespace,
        track_name: Vec<u8>,
        parameters: MessageParameters,
    ) -> Result<SubscribeResult> {
        self.subscribe_track_inner(namespace, track_name, parameters)
            .await
    }

    /// PUBLISH_NAMESPACE を発行し、REQUEST_OK または REQUEST_ERROR が返るまで待つ
    ///
    /// draft-ietf-moq-transport-23 §9.13 (PUBLISH_NAMESPACE): publisher が subscriber へ、
    /// Track Namespace Prefix に一致する namespace の track を配信できることを告知する。
    /// 拒否 (`REQUEST_ERROR`) は [`TransportError::Internal`] として返す。
    pub async fn publish_namespace(
        &mut self,
        track_namespace: TrackNamespace,
        parameters: MessageParameters,
    ) -> Result<u64> {
        // C4M の AUTHORIZATION_TOKEN を追加する
        let parameters = with_auth_parameters(parameters, &self.auth_tokens);
        let request_id = {
            let mut session = lock_session(&self.session);
            session
                .send_publish_namespace(track_namespace, parameters)
                .map_err(|e| TransportError::Internal(format!("send_publish_namespace: {e}")))?
        };
        self.drain_events().await?;
        tracing::info!("Sent PUBLISH_NAMESPACE (request_id={request_id})");
        self.wait_namespace_request_resolved(request_id).await?;
        Ok(request_id)
    }

    /// SUBSCRIBE_NAMESPACE を発行し、REQUEST_OK または REQUEST_ERROR が返るまで待つ
    ///
    /// draft-ietf-moq-transport-23 §9.14 (SUBSCRIBE_NAMESPACE): 要求の受理後は
    /// [`ClientEvent::Session`](super::ClientEvent::Session) の `NamespaceReceived` / `NamespaceDoneReceived` で
    /// 発見した namespace が届く。
    pub async fn subscribe_namespace(
        &mut self,
        track_namespace: TrackNamespace,
        parameters: MessageParameters,
    ) -> Result<u64> {
        // C4M の AUTHORIZATION_TOKEN を追加する
        let parameters = with_auth_parameters(parameters, &self.auth_tokens);
        let request_id = {
            let mut session = lock_session(&self.session);
            session
                .send_subscribe_namespace(track_namespace, parameters)
                .map_err(|e| TransportError::Internal(format!("send_subscribe_namespace: {e}")))?
        };
        self.drain_events().await?;
        tracing::info!("Sent SUBSCRIBE_NAMESPACE (request_id={request_id})");
        self.wait_namespace_request_resolved(request_id).await?;
        Ok(request_id)
    }

    /// SUBSCRIBE_TRACKS を発行し、REQUEST_OK または REQUEST_ERROR が返るまで待つ
    ///
    /// draft-ietf-moq-transport-23 §9.17 (SUBSCRIBE_TRACKS): 要求の受理後は、一致する
    /// track ごとに PUBLISH が `ClientEvent::Request` として届き、購読を作れない track は
    /// `PublishSkippedReceived` で届く。
    pub async fn subscribe_tracks(
        &mut self,
        track_namespace: TrackNamespace,
        parameters: MessageParameters,
    ) -> Result<u64> {
        // C4M の AUTHORIZATION_TOKEN を追加する
        let parameters = with_auth_parameters(parameters, &self.auth_tokens);
        let request_id = {
            let mut session = lock_session(&self.session);
            session
                .send_subscribe_tracks(track_namespace, parameters)
                .map_err(|e| TransportError::Internal(format!("send_subscribe_tracks: {e}")))?
        };
        self.drain_events().await?;
        tracing::info!("Sent SUBSCRIBE_TRACKS (request_id={request_id})");
        self.wait_namespace_request_resolved(request_id).await?;
        Ok(request_id)
    }

    /// SUBSCRIBE_NAMESPACE の response stream に NAMESPACE を送信する (publisher 側)
    ///
    /// `track_namespace` は要求の prefix の後ろに付く suffix である。
    pub async fn send_namespace(
        &mut self,
        subscription_request_id: u64,
        track_namespace_suffix: TrackNamespace,
        parameters: MessageParameters,
    ) -> Result<()> {
        {
            let mut session = lock_session(&self.session);
            session
                .send_namespace(subscription_request_id, track_namespace_suffix, parameters)
                .map_err(|e| TransportError::Internal(format!("send_namespace: {e}")))?;
        }
        self.drain_events().await
    }

    /// SUBSCRIBE_NAMESPACE の response stream に NAMESPACE_DONE を送信する (publisher 側)
    pub async fn send_namespace_done(
        &mut self,
        subscription_request_id: u64,
        track_namespace_suffix: TrackNamespace,
    ) -> Result<()> {
        {
            let mut session = lock_session(&self.session);
            session
                .send_namespace_done(subscription_request_id, track_namespace_suffix)
                .map_err(|e| TransportError::Internal(format!("send_namespace_done: {e}")))?;
        }
        self.drain_events().await
    }

    /// SUBSCRIBE_TRACKS の response stream に PUBLISH_SKIPPED を送信する (publisher 側)
    ///
    /// `track_namespace_suffix` は要求の prefix の後ろに付く suffix である。
    pub async fn send_publish_skipped(
        &mut self,
        subscription_request_id: u64,
        track_namespace_suffix: TrackNamespace,
        track_name: Vec<u8>,
    ) -> Result<()> {
        {
            let mut session = lock_session(&self.session);
            session
                .send_publish_skipped(subscription_request_id, track_namespace_suffix, track_name)
                .map_err(|e| TransportError::Internal(format!("send_publish_skipped: {e}")))?;
        }
        self.drain_events().await
    }

    /// namespace 系 request の応答待ち
    ///
    /// `wait_subscription_resolved` と同じ待ち方で、Session の state が Established /
    /// Terminated のどちらになるまで駆動する。
    async fn wait_namespace_request_resolved(&mut self, request_id: u64) -> Result<()> {
        loop {
            self.tick_now();
            self.drain_events().await?;
            let (established, terminated) = {
                let session = lock_session(&self.session);
                if session.state() != SessionState::Established {
                    return Err(TransportError::Internal(
                        "session closed while waiting for a request response".to_string(),
                    ));
                }
                let state = session
                    .publish_namespace_request(request_id)
                    .map(|entry| entry.state)
                    .or_else(|| {
                        session
                            .namespace_subscription(request_id)
                            .map(|entry| entry.state)
                    })
                    .or_else(|| {
                        session
                            .track_subscription(request_id)
                            .map(|entry| entry.state)
                    });
                match state {
                    Some(NamespaceRequestState::Established) => (true, false),
                    Some(NamespaceRequestState::Terminated) => (false, true),
                    _ => (false, false),
                }
            };
            if established {
                return Ok(());
            }
            if terminated {
                let detail = self
                    .idle_driver()
                    .request_error(request_id)
                    .map(|(code, reason)| {
                        format!(": code={code} reason={}", crate::sanitize_for_log(reason))
                    })
                    .unwrap_or_default();
                return Err(TransportError::Internal(format!(
                    "request {request_id} rejected{detail}"
                )));
            }
            if let Ok(result) =
                tokio::time::timeout(Duration::from_millis(50), self.pump_once()).await
            {
                result?;
            }
        }
    }

    /// 自側が持つ購読の track 名を返す (publisher 側)
    ///
    /// `SessionEvent::OpenFillFetchStream` は track 名を持たないため、その
    /// `subscription_request_id` (fill 対象 subscription の Request ID) を渡して
    /// FILL_PARAMETERS 付き SUBSCRIBE / REQUEST_UPDATE (§9.19.15) が対象とする track を引く。
    /// 回収済みの request では `None` を返す (`Subscription` は `Pending` でも存在する)。
    pub fn subscription_track_name(&self, subscription_request_id: u64) -> Option<Vec<u8>> {
        lock_session(&self.session)
            .subscription(subscription_request_id)
            .map(|subscription| subscription.track_name.clone())
    }

    /// 自側が持つ購読の GROUP_ORDER パラメータ値を返す (publisher 側)
    ///
    /// draft-ietf-moq-transport-23 §9.19.8 (GROUP ORDER Parameter): GROUP_ORDER は SUBSCRIBE
    /// に載り、省略時は publisher の選好 (`DEFAULT_PUBLISHER_GROUP_ORDER`) または Ascending に
    /// なる。`SessionEvent::OpenFillFetchStream` は GROUP_ORDER を運ばないため、fill fetch
    /// stream が継承する購読の GROUP_ORDER を引くために使う。回収済みの request では
    /// `None` を返す。
    pub fn subscription_group_order(&self, subscription_request_id: u64) -> Option<u8> {
        lock_session(&self.session)
            .subscription(subscription_request_id)
            .and_then(|subscription| subscription.group_order)
    }

    /// SUBSCRIBE を発行して確立まで待ち、結果を組み立てる
    async fn subscribe_track_inner(
        &mut self,
        namespace: TrackNamespace,
        track_name: Vec<u8>,
        mut parameters: MessageParameters,
    ) -> Result<SubscribeResult> {
        // C4M の AUTHORIZATION_TOKEN を追加する。呼び出し側が渡した LOCATION_FILTER などは
        // そのまま残す (draft-ietf-moq-transport-23 §9.19.2 (AUTHORIZATION TOKEN Parameter))
        parameters = with_auth_parameters(parameters, &self.auth_tokens);
        // 呼び出し側が SUBSCRIBER_PRIORITY を指定していればそれを優先し、既定値は
        // 指定が無い場合だけ追加する (draft-ietf-moq-transport-23 §9.19.7)
        parameters = with_default_subscriber_priority(parameters);
        let request_id = {
            let mut session = lock_session(&self.session);
            session
                .send_subscribe(namespace, track_name, parameters)
                .map_err(|e| TransportError::Internal(format!("send_subscribe: {e}")))?
        };
        self.drain_events().await?;
        self.wait_subscription_resolved(request_id).await?;
        let (request_id, track_alias, largest_object, track_properties) = {
            let session = lock_session(&self.session);
            let sub = session
                .subscription(request_id)
                .ok_or_else(|| TransportError::Internal("subscription disappeared".into()))?;
            let track_alias = sub.track_alias.ok_or_else(|| {
                TransportError::Internal("SUBSCRIBE_OK without track_alias".into())
            })?;
            (
                sub.request_id,
                track_alias,
                sub.largest_location,
                sub.peer_track_properties.clone(),
            )
        };
        tracing::info!("SUBSCRIBE_OK: request_id={request_id}, alias={track_alias}");
        Ok(SubscribeResult {
            request_id,
            track_alias,
            largest_object,
            track_properties,
        })
    }

    /// FETCH を発行する (subscriber 側)
    ///
    /// draft-ietf-moq-transport-23 §9.11 (FETCH)。取り出す範囲は LOCATION_FILTER パラメータで
    /// 指定する。応答は [`ClientEvent::Session`](super::ClientEvent::Session) の [`SessionEvent::FetchOkReceived`](shiguredo_moqt::session::types::SessionEvent::FetchOkReceived)
    /// (応答範囲の終端 Location) または [`SessionEvent::RequestErrorReceived`](shiguredo_moqt::session::types::SessionEvent::RequestErrorReceived) として届く。
    /// 拒否 (REQUEST_ERROR) は [`MoqtClient::next_event`] で届き、Retry Interval
    /// (`retry_interval`) と Error Details (`error_details`。REDIRECT の移動先は
    /// `error_details.redirect()`) も含む。
    /// 応答範囲の終端は LARGEST_OBJECT が要求範囲内ならその値、そうでなければ要求で明示した
    /// End Location になる (§3.2 (Fetch) / §3.2.2 (Gaps in a Fetch Stream))。Track の終端は
    /// 応答ストリームの End of Group / End of Track で届く (§11.4.2.2 (Prior Object Fields))。
    /// FETCH_OK のあと、応答の Object と End of Range は peer が開いた uni stream に載るため、
    /// [`DataPlaneHandle::recv_data_stream_type`](super::DataPlaneHandle::recv_data_stream_type) などで読む。
    ///
    /// track に紐づく C4M 認可トークンは、SUBSCRIBE / REQUEST_UPDATE と同じく
    /// AUTHORIZATION_TOKEN (0x03) としてすべて付与する
    /// (draft-ietf-moq-msf-02 §11.5.3 (Presenting Authorization))。
    ///
    /// # Errors
    ///
    /// Session が確立していない場合、peer の GOAWAY を受信済みの場合、パラメータが
    /// §9.11 / §9.19 の規則に反する場合に [`TransportError`] になる。
    pub async fn fetch(
        &mut self,
        namespace: TrackNamespace,
        track_name: Vec<u8>,
        parameters: MessageParameters,
    ) -> Result<u64> {
        let parameters = with_auth_parameters(parameters, &self.auth_tokens);
        let request_id = {
            let mut session = lock_session(&self.session);
            session
                .send_fetch(namespace, track_name, parameters)
                .map_err(|e| TransportError::Internal(format!("send_fetch: {e}")))?
        };
        tracing::info!("Sent FETCH: request_id={request_id}");
        self.drain_events().await?;
        Ok(request_id)
    }

    async fn wait_subscription_resolved(&mut self, request_id: u64) -> Result<()> {
        loop {
            // 応答を待つ間も Session の期限を進める。これがないと、応答を返さない peer に
            // 対して control message timeout が発火せず、移行処理が transport の切断まで
            // 戻らなくなる。
            self.tick_now();
            self.drain_events().await?;
            {
                let session = lock_session(&self.session);
                if session.state() != SessionState::Established {
                    return Err(TransportError::Internal(
                        "session closed while waiting for a request response".to_string(),
                    ));
                }
            }
            let state = {
                let session = lock_session(&self.session);
                session.subscription(request_id).map(|sub| sub.state)
            };
            match state {
                Some(SubscriptionState::Established) => return Ok(()),
                Some(SubscriptionState::Terminated) => {
                    // 拒否の理由が分かっていれば添える (relay 側の判断を調べるため)
                    let detail = self
                        .idle_driver()
                        .request_error(request_id)
                        .map(|(code, reason)| {
                            format!(
                                ": code={code} normalized_code={} reason={}",
                                normalize_request_error_code(code),
                                crate::sanitize_for_log(reason)
                            )
                        })
                        .unwrap_or_default();
                    return Err(TransportError::Internal(format!(
                        "request {request_id} rejected{detail}"
                    )));
                }
                _ => {}
            }
            // メッセージ到着だけを待つと、応答を返さない peer に対して tick が進まず
            // control message timeout が発火しない。短い周期で待ちを区切り、次のループ
            // 先頭で時刻を進める (`pump_once` は select! で作られており、キャンセルしても
            // チャネルからメッセージを取りこぼさない)。
            match tokio::time::timeout(Duration::from_millis(50), self.pump_once()).await {
                Ok(result) => result?,
                // タイムアウトしたら次のループ先頭で tick を進める
                Err(_) => continue,
            }
        }
    }

    /// FETCH の bidi request stream を STOP_SENDING と RESET_STREAM で終端する
    ///
    /// draft-ietf-moq-transport-23 §3.2.4 (Fetch State Management) は、FETCH を取り消す
    /// subscriber に bidi request stream への STOP_SENDING を MUST で求める。
    /// draft 由来の仕様であり将来変更されうる。
    pub async fn stop_fetch_sending(&mut self, request_id: u64) -> Result<()> {
        self.finish_driver_work().await?;
        {
            let mut session = lock_session(&self.session);
            session
                .send_fetch_stop_sending(request_id)
                .map_err(|e| TransportError::Internal(format!("send_fetch_stop_sending: {e}")))?;
        }
        self.reset_request(request_id, false).await
    }

    /// 購読を打ち切り、要求ストリームの両方向を終端する。
    ///
    /// STOP_SENDING / RESET_STREAM の送出だけが失敗した場合は警告を記録して継続する。
    pub async fn stop_sending(&mut self, request_id: u64) -> Result<()> {
        self.finish_driver_work().await?;
        {
            let mut session = lock_session(&self.session);
            session
                .stop_sending(request_id)
                .map_err(|e| TransportError::Internal(format!("stop_sending: {e}")))?;
        }
        self.reset_request(request_id, true).await
    }

    /// 指定した request に対して REQUEST_UPDATE を送信する (subscriber 側)
    ///
    /// SUBSCRIBE / PUBLISH と同じ C4M 認可トークンを AUTHORIZATION_TOKEN (0x03) として
    /// 載せる。更新対象の track に紐づくトークンは、SUBSCRIBE などの元の要求だけで
    /// なく REQUEST_UPDATE にも付与しなければならない
    /// (draft-ietf-moq-msf-02 §11.5.3 (Presenting Authorization))。
    pub async fn send_request_update(
        &mut self,
        request_id: u64,
        parameters: MessageParameters,
    ) -> Result<()> {
        let parameters = with_auth_parameters(parameters, &self.auth_tokens);
        {
            let mut session = lock_session(&self.session);
            session
                .send_request_update(request_id, parameters)
                .map_err(|e| TransportError::Internal(format!("send_request_update: {e}")))?;
        }
        self.drain_events().await?;
        tracing::info!("Sent REQUEST_UPDATE (request_id={request_id})");
        Ok(())
    }

    /// GOAWAY を送信する (draft-ietf-moq-transport-23 §9.2 (GOAWAY))
    ///
    /// graceful shutdown の開始を peer に通知する。
    pub async fn send_goaway(&mut self, new_session_uri: Vec<u8>, timeout_ms: u64) -> Result<()> {
        {
            let mut session = lock_session(&self.session);
            session
                .send_goaway(new_session_uri, timeout_ms)
                .map_err(|e| TransportError::Internal(format!("send_goaway: {e}")))?;
        }
        self.drain_events().await?;
        tracing::info!("Sent GOAWAY (timeout={timeout_ms}ms)");
        Ok(())
    }
}
