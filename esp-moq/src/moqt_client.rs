//! `shiguredo_moqt::session::core::Session` を tokio I/O 層と結線する MOQT クライアント
//!
//! sans-I/O な [`Session`](shiguredo_moqt::session::core::Session) を核に、QUIC の制御ストリームと
//! bidi request stream を駆動する。publisher / subscriber の双方が共有する。
//!
//! # 構造
//!
//! - control stream: uni 送信用 + uni 受信用の 1 ペア (draft-ietf-moq-transport-23 §6.3 (Session initialization))
//! - bidi request stream: 自側が開く PUBLISH / SUBSCRIBE と peer 起点の request を `bidi_sends` に保持する
//! - data stream: 利用側が [`DataPlaneHandle`] 経由で `Session` に通知する
//! - 受信は `tokio::spawn` した task で行い、`mpsc` 経由でメインループに集約する
//!
//! 実装は責務ごとのサブモジュールに分割し、公開 API はこのモジュール直下へ
//! まとめて再公開する。利用側は `moqt_client::MoqtClient` のように参照する。

mod client;
mod control;
mod data_plane;
mod drain;
mod driver;
mod event;
mod fetch_headers;
mod handshake;
mod request;
mod response;
mod tasks;

#[cfg(test)]
mod tests;

pub use client::MoqtClient;
pub use control::{ControlIncoming, ControlStream, StreamRead};
pub use data_plane::DataPlaneHandle;
pub use event::{
    ClientEvent, IncomingRequest, IncomingRequestUpdate, ObjectFilterOutcome, SubscribeResult,
};
pub use fetch_headers::{FetchHeaderRegistration, FetchHeaderResolution, PendingFetchHeader};
pub use response::FetchResponseWriter;
