//! CAT 認可トークンのクレームと MOQT スコープを表示するモーダル
//!
//! URI の `cat` パラメータから取り出したトークンをデコードし、クレームと
//! パーミッションを 1 ページにまとめて表示する。署名の検証は行わない。

use super::*;

use shiguredo_moqt::c4m::cat::{CatClaims, CatToken, ClaimValidationOptions};
use shiguredo_moqt::c4m::{Match, MoqtAction, MoqtClaim, NamespaceMatch};

/// LVGL の `LV_SIZE_CONTENT` (高さを内容に合わせる指定)
const LV_SIZE_CONTENT: i32 = 0x3fff_ffff;

/// URI の `cat` パラメータから表示用の内容を準備する
pub(super) fn prepare_cat_content(moqt_uri: &str) {
    let content = build_cat_content(moqt_uri);
    let mut ui = ui();
    ui.cat_content = content;
}

/// URI から CAT の表示内容を組み立てる
fn build_cat_content(moqt_uri: &str) -> Option<String> {
    let url = shiguredo_moqt::moqt_uri::parse_url(moqt_uri).ok()?;
    if url.cat_tokens.is_empty() {
        return None;
    }

    let token_count = url.cat_tokens.len();
    let mut sections = Vec::new();
    for (index, token_bytes) in url.cat_tokens.iter().enumerate() {
        let prefix = if token_count > 1 {
            format!("CAT {}/{} - ", index + 1, token_count)
        } else {
            String::new()
        };
        match CatToken::decode(token_bytes.as_slice()) {
            Ok(token) => {
                sections.push(format!("{prefix}CLAIMS\n{}", format_claims(&token)));
                sections.push(format!(
                    "{prefix}MOQT SCOPES\n{}",
                    format_scopes(token.claims())
                ));
            }
            Err(error) => {
                log::warn!("CAT token decode failed: {error}");
                sections.push(format!(
                    "{prefix}CAT ERROR\nCAT token decode failed:\n{error}"
                ));
            }
        }
    }
    Some(sections.join("\n\n"))
}

/// クレームを表示用のテキストにする
fn format_claims(token: &CatToken) -> String {
    let claims = token.claims();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0);
    let options = ClaimValidationOptions {
        reference_time_seconds: now,
        ..Default::default()
    };
    let validity = match claims.validate(&options) {
        Ok(()) => "valid at the current time".to_owned(),
        Err(error) => format!("invalid: {error}"),
    };

    let mut body = String::new();
    body.push_str(&format!("format: {:?}\n", token.format()));
    if let Some(algorithm) = token.header().algorithm {
        body.push_str(&format!("alg: {algorithm:?}\n"));
    }
    body.push_str(&format!("validity: {validity}\n"));
    if let Some(issuer) = &claims.issuer {
        body.push_str(&format!("iss: {issuer}\n"));
    }
    if let Some(subject) = &claims.subject {
        body.push_str(&format!("sub: {subject}\n"));
    }
    if !claims.audience.is_empty() {
        body.push_str(&format!("aud: {}\n", claims.audience.join(", ")));
    }
    if let Some(expiration) = claims.expiration {
        body.push_str(&format!("exp: {}\n", format_number(expiration)));
    }
    if let Some(not_before) = claims.not_before {
        body.push_str(&format!("nbf: {}\n", format_number(not_before)));
    }
    if let Some(issued_at) = claims.issued_at {
        body.push_str(&format!("iat: {}\n", format_number(issued_at)));
    }
    if let Some(cwt_id) = &claims.cwt_id {
        body.push_str(&format!("cti: {}\n", hex_bytes(cwt_id)));
    }
    if let Some(moqt_reval) = claims.moqt_reval {
        body.push_str(&format!(
            "moqt-reval: {} (seconds)\n",
            format_number(moqt_reval)
        ));
    }
    if let Some(catdpop) = &claims.catdpop {
        body.push_str(&format!(
            "catdpop: window={} honor-jti={}\n",
            catdpop
                .window_seconds
                .map(format_number)
                .unwrap_or_else(|| "-".to_owned()),
            catdpop
                .honor_jti
                .map(|value| value.to_string())
                .unwrap_or_else(|| "-".to_owned())
        ));
    }
    if !claims.raw.is_empty() {
        body.push_str(&format!("raw: {} unparsed claims\n", claims.raw.len()));
    }
    body
}

/// MOQT スコープを表示用のテキストにする
///
/// 旧 draft-01 のトークンは `moqt` クレームをキー 327 に持つため、
/// 現行の型付きフィールドが無い場合は raw からフォールバックしてデコードする。
fn format_scopes(claims: &CatClaims) -> String {
    let legacy_claim = if claims.moqt.is_none() {
        match claims
            .raw
            .iter()
            .find_map(|(key, value)| (key.as_int() == Some(327)).then_some(value))
        {
            Some(value) => match MoqtClaim::decode(value) {
                Ok(moqt) => Some(moqt),
                Err(error) => {
                    return format!("failed to decode legacy moqt claim (key 327): {error}");
                }
            },
            None => None,
        }
    } else {
        None
    };
    let (moqt, legacy) = if let Some(moqt) = claims.moqt.as_ref() {
        (moqt, false)
    } else if let Some(legacy) = legacy_claim.as_ref() {
        (legacy, true)
    } else {
        return "no moqt claim".to_owned();
    };
    if moqt.scopes.is_empty() {
        return "no moqt scopes".to_owned();
    }

    let mut body = String::new();
    if legacy {
        body.push_str("claim key: 327 (legacy draft-01)\n\n");
    }
    for (index, scope) in moqt.scopes.iter().enumerate() {
        if index > 0 {
            body.push('\n');
        }
        body.push_str(&format!("scope {index}:\n"));
        body.push_str(&format!("  actions: {}\n", format_actions(&scope.actions)));
        body.push_str(&format!(
            "  namespace: {}\n",
            format_namespace(&scope.namespace)
        ));
        body.push_str(&format!(
            "  track: {}\n",
            scope
                .track
                .as_ref()
                .map(format_match)
                .unwrap_or_else(|| "any".to_owned())
        ));
    }
    body.trim_end().to_owned()
}

/// アクション番号をメッセージ名にする
fn format_actions(actions: &[i64]) -> String {
    let mut names: Vec<String> = Vec::new();
    for action in actions {
        let name = MoqtAction::from_key(*action)
            .map(|action| action.name().to_owned())
            .unwrap_or_else(|| action.to_string());
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.join(", ")
}

/// namespace のマッチ列を表示用の文字列にする
fn format_namespace(namespace: &[NamespaceMatch]) -> String {
    if namespace.is_empty() {
        return "any".to_owned();
    }
    namespace
        .iter()
        .map(|namespace_match| match namespace_match {
            NamespaceMatch::Match(matcher) => format_match(matcher),
            NamespaceMatch::End => "end".to_owned(),
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// バイト列のマッチを表示用の文字列にする
fn format_match(matcher: &Match) -> String {
    match matcher {
        Match::Exact(value) => format_bytes(value),
        Match::Prefix(value) => format!("prefix:{}", format_bytes(value)),
        Match::Suffix(value) => format!("suffix:{}", format_bytes(value)),
    }
}

/// バイト列を UTF-8 なら引用符付き、そうでなければ 16 進で表示する
fn format_bytes(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => format!("{text:?}"),
        Err(_) => format!("0x{}", hex_bytes(bytes)),
    }
}

/// バイト列を小文字の 16 進文字列にする
fn hex_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use core::fmt::Write;
        write!(out, "{byte:02x}").expect("writing to String cannot fail");
    }
    out
}

/// 数値を整数なら小数点なしで表示する
fn format_number(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value}")
    }
}

/// URI カードに CAT ボタンを作る
pub(super) unsafe fn build_cat_button(uri_card: *mut lv::lv_obj_t, ui: &mut UiWidgets) {
    let button = unsafe { lv::lv_button_create(uri_card) };
    unsafe {
        lv::lv_obj_set_pos(button, ENDPOINT_CARD_WIDTH - 110, 4);
        lv::lv_obj_set_size(button, 96, 30);
        lv::lv_obj_set_style_bg_color(button, lv::lv_color_hex(COLOR_ACCENT), PART_MAIN);
        lv::lv_obj_set_style_bg_opa(button, OPA_COVER, PART_MAIN);
        lv::lv_obj_set_style_border_width(button, 0, PART_MAIN);
        lv::lv_obj_set_style_radius(button, 15, PART_MAIN);
        lv::lv_obj_set_style_shadow_width(button, 0, PART_MAIN);
        lv::lv_obj_set_style_pad_all(button, 0, PART_MAIN);
    }
    let label = unsafe { create_label(button, "CAT", font_20(), COLOR_BACKGROUND) };
    unsafe {
        lv::lv_obj_center(label);
        lv::lv_obj_add_event_cb(
            button,
            Some(cat_button_event_callback),
            lv::lv_event_code_t_LV_EVENT_CLICKED,
            core::ptr::null_mut(),
        );
    }
    ui.cat_button = button;
    if ui.cat_content.is_none() {
        unsafe {
            lv::lv_obj_add_flag(button, lv::lv_obj_flag_t_LV_OBJ_FLAG_HIDDEN);
        }
    }
}

/// CAT パーミッションのモーダルを構築する
pub(super) unsafe fn build_cat_modal(screen: *mut lv::lv_obj_t, ui: &mut UiWidgets) {
    let overlay = unsafe { lv::lv_obj_create(screen) };
    unsafe {
        lv::lv_obj_set_pos(overlay, 0, 0);
        lv::lv_obj_set_size(overlay, SCREEN_WIDTH, SCREEN_HEIGHT);
        lv::lv_obj_set_style_bg_color(overlay, lv::lv_color_hex(0x000000), PART_MAIN);
        lv::lv_obj_set_style_bg_opa(overlay, OPA_50, PART_MAIN);
        lv::lv_obj_set_style_border_width(overlay, 0, PART_MAIN);
        lv::lv_obj_set_style_radius(overlay, 0, PART_MAIN);
        lv::lv_obj_set_style_pad_all(overlay, 0, PART_MAIN);
        lv::lv_obj_set_scrollable(overlay, false);
        lv::lv_obj_add_flag(overlay, lv::lv_obj_flag_t_LV_OBJ_FLAG_CLICKABLE);
        lv::lv_obj_add_flag(overlay, lv::lv_obj_flag_t_LV_OBJ_FLAG_HIDDEN);
    }

    let panel = unsafe { create_card(overlay, 20, 20, 440, 440) };
    let title = unsafe { create_label(panel, "CAT PERMISSIONS", font_20(), COLOR_ACCENT) };
    unsafe {
        lv::lv_obj_set_pos(title, 16, 10);
    }

    let body_container = unsafe { create_card(panel, 16, 48, 408, 320) };
    unsafe {
        lv::lv_obj_set_style_bg_color(
            body_container,
            lv::lv_color_hex(COLOR_BACKGROUND),
            PART_MAIN,
        );
        lv::lv_obj_set_scrollable(body_container, true);
    }
    let body = unsafe { create_label(body_container, "", font_jp_16(), COLOR_TEXT_PRIMARY) };
    unsafe {
        lv::lv_obj_set_pos(body, 12, 10);
        lv::lv_obj_set_width(body, 376);
        lv::lv_obj_set_height(body, LV_SIZE_CONTENT);
        lv::lv_label_set_long_mode(body, lv::lv_label_long_mode_t_LV_LABEL_LONG_MODE_WRAP);
        lv::lv_obj_set_style_text_line_space(body, 6, PART_MAIN);
    }

    let close_button = create_modal_button(
        panel,
        264,
        384,
        160,
        "CLOSE",
        Some(cat_modal_close_event_callback),
    );

    ui.cat_modal = overlay;
    ui.cat_modal_body = body;
    ui.cat_modal_close_button = close_button;
}

/// モーダル用のボタンを作る
fn create_modal_button(
    parent: *mut lv::lv_obj_t,
    x: i32,
    y: i32,
    width: i32,
    text: &str,
    callback: lv::lv_event_cb_t,
) -> *mut lv::lv_obj_t {
    let button = unsafe { lv::lv_button_create(parent) };
    unsafe {
        lv::lv_obj_set_pos(button, x, y);
        lv::lv_obj_set_size(button, width, 44);
        lv::lv_obj_set_style_bg_color(button, lv::lv_color_hex(COLOR_CARD_BACKGROUND), PART_MAIN);
        lv::lv_obj_set_style_bg_opa(button, OPA_COVER, PART_MAIN);
        lv::lv_obj_set_style_border_color(button, lv::lv_color_hex(COLOR_ACCENT), PART_MAIN);
        lv::lv_obj_set_style_border_width(button, 1, PART_MAIN);
        lv::lv_obj_set_style_radius(button, 22, PART_MAIN);
        lv::lv_obj_set_style_shadow_width(button, 0, PART_MAIN);
        lv::lv_obj_set_style_pad_all(button, 0, PART_MAIN);
    }
    let label = unsafe { create_label(button, text, font_20(), COLOR_TEXT_PRIMARY) };
    unsafe {
        lv::lv_obj_center(label);
        lv::lv_obj_add_event_cb(
            button,
            callback,
            lv::lv_event_code_t_LV_EVENT_CLICKED,
            core::ptr::null_mut(),
        );
    }
    button
}

/// CAT ボタンのタップでモーダルを開く
pub(super) unsafe extern "C" fn cat_button_event_callback(event: *mut lv::lv_event_t) {
    if unsafe { lv::lv_event_get_code(event) } != lv::lv_event_code_t_LV_EVENT_CLICKED {
        return;
    }
    open_cat_modal();
}

/// CAT モーダルを開く
fn open_cat_modal() {
    let ui = ui();
    if ui.cat_modal.is_null() {
        return;
    }
    let Some(content) = ui.cat_content.as_deref() else {
        return;
    };
    let body = ui.cat_modal_body;
    let font = if content.is_ascii() {
        font_20()
    } else {
        font_jp_16()
    };
    unsafe {
        lv::lv_obj_set_style_text_font(body, font, PART_MAIN);
    }
    set_label_text(body, content);
    let parent = unsafe { lv::lv_obj_get_parent(body) };
    if !parent.is_null() {
        unsafe {
            lv::lv_obj_scroll_to_y(parent, 0, false);
        }
    }
    // モーダルはスクロールする画面の先頭に置いてあるため、画面を上まで戻してから表示する。
    let screen = unsafe { lv::lv_obj_get_parent(ui.cat_modal) };
    if !screen.is_null() {
        unsafe {
            lv::lv_obj_scroll_to_y(screen, 0, false);
        }
    }
    unsafe {
        lv::lv_obj_remove_flag(ui.cat_modal, lv::lv_obj_flag_t_LV_OBJ_FLAG_HIDDEN);
    }
    log::info!("CAT permissions modal opened");
}

/// CAT モーダルを閉じる
fn close_cat_modal() {
    let ui = ui();
    if ui.cat_modal.is_null() {
        return;
    }
    unsafe {
        lv::lv_obj_add_flag(ui.cat_modal, lv::lv_obj_flag_t_LV_OBJ_FLAG_HIDDEN);
    }
}

/// モーダルを閉じる
pub(super) unsafe extern "C" fn cat_modal_close_event_callback(event: *mut lv::lv_event_t) {
    if unsafe { lv::lv_event_get_code(event) } != lv::lv_event_code_t_LV_EVENT_CLICKED {
        return;
    }
    close_cat_modal();
}
