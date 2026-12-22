//! peer からの SUBSCRIBE / REQUEST_UPDATE への応答と、セッションイベントの処理

use super::*;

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
            _ => {
                tracing::warn!(
                    "rejecting an unsupported peer request: request_id={request_id} kind={request_kind}"
                );
                self.client
                    .send_request_error(request_id, REQUEST_DOES_NOT_EXIST, "unsupported request")
                    .await
                    .map_err(|error| format!("failed to reject a peer request: {error}"))?;
            }
        }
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
            ClientEvent::Session(_) => Ok(true),
        }
    }
}
