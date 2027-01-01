//! 480x480 の画面を組み立てる (ヘッダー、接続先、ボタン、プレビュー枠、統計カード)
//!
//! 480x480 の縦画面に収まらない統計や接続先は、縦スクロールで参照できるようにする。

use super::*;

/// 統計カードとして表示する項目。6 項目を 2 列 x 3 行に並べる。
const VISIBLE_STAT_CARDS: [usize; 6] = [
    STAT_CARD_H264_FPS,
    STAT_CARD_H264_BITRATE,
    STAT_CARD_OPUS_BITRATE,
    STAT_CARD_OPUS_PACKET_RATE,
    STAT_CARD_HEAP_FREE,
    STAT_CARD_NETWORK_IP,
];

pub(super) unsafe fn build_screen(screen: *mut lv::lv_obj_t) {
    let mut ui = ui();
    unsafe {
        lv::lv_obj_set_style_bg_color(screen, lv::lv_color_hex(COLOR_BACKGROUND), PART_MAIN);
        lv::lv_obj_set_style_bg_opa(screen, OPA_COVER, PART_MAIN);
        lv::lv_obj_set_style_pad_all(screen, 0, PART_MAIN);
        lv::lv_obj_set_scrollable(screen, true);
        lv::lv_obj_set_scroll_dir(screen, lv::lv_dir_t_LV_DIR_VER);

        // ヘッダー左側のタイトルとサブタイトル。
        let title_label = create_label(screen, "corep4x-moq", font_20(), COLOR_ACCENT);
        lv::lv_obj_set_pos(title_label, 16, 6);
        let subtitle_label = create_label(
            screen,
            "CoreP4X / USB UVC + OPUS + H.264",
            font_14(),
            COLOR_TEXT_MUTED,
        );
        lv::lv_obj_set_pos(subtitle_label, 16, 30);

        // ヘッダー右側の稼働時間と状態ピル。
        ui.uptime_label = create_label(screen, "UP 00:00:00", font_14(), COLOR_TEXT_SECONDARY);
        lv::lv_obj_set_size(ui.uptime_label, UPTIME_LABEL_WIDTH, 20);
        lv::lv_obj_set_style_text_align(
            ui.uptime_label,
            lv::lv_text_align_t_LV_TEXT_ALIGN_RIGHT,
            PART_MAIN,
        );
        lv::lv_obj_align(ui.uptime_label, lv::lv_align_t_LV_ALIGN_TOP_RIGHT, -12, 6);

        ui.state_pill_label = create_label(screen, "STARTING", font_14(), COLOR_TEXT_PRIMARY);
        lv::lv_obj_set_size(ui.state_pill_label, STATE_PILL_WIDTH, STATE_PILL_HEIGHT);
        lv::lv_obj_set_style_text_align(
            ui.state_pill_label,
            lv::lv_text_align_t_LV_TEXT_ALIGN_CENTER,
            PART_MAIN,
        );
        lv::lv_obj_set_style_bg_color(
            ui.state_pill_label,
            lv::lv_color_hex(COLOR_STATE_STARTING),
            PART_MAIN,
        );
        lv::lv_obj_set_style_bg_opa(ui.state_pill_label, OPA_COVER, PART_MAIN);
        lv::lv_obj_set_style_radius(ui.state_pill_label, STATE_PILL_HEIGHT / 2, PART_MAIN);
        lv::lv_obj_set_style_pad_top(ui.state_pill_label, STATE_PILL_PAD_TOP, PART_MAIN);
        lv::lv_obj_set_style_pad_bottom(ui.state_pill_label, 0, PART_MAIN);
        lv::lv_obj_set_style_pad_left(ui.state_pill_label, 0, PART_MAIN);
        lv::lv_obj_set_style_pad_right(ui.state_pill_label, 0, PART_MAIN);
        lv::lv_obj_align(
            ui.state_pill_label,
            lv::lv_align_t_LV_ALIGN_TOP_RIGHT,
            -12,
            28,
        );

        // ヘッダーと本文を分ける細い罫線。
        let divider = lv::lv_obj_create(screen);
        lv::lv_obj_set_pos(divider, 16, HEADER_DIVIDER_Y);
        lv::lv_obj_set_size(divider, SCREEN_WIDTH - 32, 1);
        lv::lv_obj_set_style_bg_color(divider, lv::lv_color_hex(COLOR_CARD_BORDER), PART_MAIN);
        lv::lv_obj_set_style_bg_opa(divider, OPA_COVER, PART_MAIN);
        lv::lv_obj_set_style_border_width(divider, 0, PART_MAIN);
        lv::lv_obj_set_style_radius(divider, 0, PART_MAIN);
        lv::lv_obj_set_style_pad_all(divider, 0, PART_MAIN);
        lv::lv_obj_set_scrollable(divider, false);

        // 配信の PUBLISH/STOP を切り替える大きなトグルボタン。
        let publish_button = lv::lv_button_create(screen);
        lv::lv_obj_set_pos(publish_button, PUBLISH_BUTTON_X, PUBLISH_BUTTON_Y);
        lv::lv_obj_set_size(publish_button, PUBLISH_BUTTON_WIDTH, PUBLISH_BUTTON_HEIGHT);
        lv::lv_obj_set_style_bg_color(publish_button, lv::lv_color_hex(COLOR_PUBLISH), PART_MAIN);
        lv::lv_obj_set_style_bg_opa(publish_button, OPA_COVER, PART_MAIN);
        lv::lv_obj_set_style_border_color(
            publish_button,
            lv::lv_color_hex(COLOR_PUBLISH_BORDER),
            PART_MAIN,
        );
        lv::lv_obj_set_style_border_width(publish_button, 2, PART_MAIN);
        lv::lv_obj_set_style_radius(publish_button, 14, PART_MAIN);
        lv::lv_obj_set_style_shadow_width(publish_button, 0, PART_MAIN);
        lv::lv_obj_set_style_pad_all(publish_button, 0, PART_MAIN);
        ui.publish_button_label =
            create_label(publish_button, "STOP", font_28(), COLOR_TEXT_PRIMARY);
        lv::lv_obj_center(ui.publish_button_label);
        lv::lv_obj_add_event_cb(
            publish_button,
            Some(publish_button_event_callback),
            lv::lv_event_code_t_LV_EVENT_CLICKED,
            core::ptr::null_mut(),
        );

        // プレビュー枠。USB カメラの 640x480 を半分の 320x240 で表示する。
        ui.preview_frame = lv::lv_obj_create(screen);
        lv::lv_obj_set_pos(ui.preview_frame, PREVIEW_X, PREVIEW_Y);
        lv::lv_obj_set_size(ui.preview_frame, PREVIEW_FRAME_WIDTH, PREVIEW_FRAME_HEIGHT);
        lv::lv_obj_set_style_bg_color(
            ui.preview_frame,
            lv::lv_color_hex(COLOR_PREVIEW_BACKGROUND),
            PART_MAIN,
        );
        lv::lv_obj_set_style_bg_opa(ui.preview_frame, OPA_COVER, PART_MAIN);
        lv::lv_obj_set_style_border_color(
            ui.preview_frame,
            lv::lv_color_hex(COLOR_CARD_BORDER),
            PART_MAIN,
        );
        lv::lv_obj_set_style_border_width(ui.preview_frame, PREVIEW_FRAME_BORDER, PART_MAIN);
        lv::lv_obj_set_style_radius(ui.preview_frame, 10, PART_MAIN);
        lv::lv_obj_set_style_pad_all(ui.preview_frame, 0, PART_MAIN);
        lv::lv_obj_set_scrollable(ui.preview_frame, false);
        lv::lv_obj_add_flag(ui.preview_frame, lv::lv_obj_flag_t_LV_OBJ_FLAG_CLICKABLE);
        lv::lv_obj_add_event_cb(
            ui.preview_frame,
            Some(preview_tap_event_callback),
            lv::lv_event_code_t_LV_EVENT_CLICKED,
            core::ptr::null_mut(),
        );

        ui.preview_canvas = lv::lv_canvas_create(ui.preview_frame);
        lv::lv_obj_align(ui.preview_canvas, lv::lv_align_t_LV_ALIGN_CENTER, 0, 0);
        lv::lv_obj_set_size(ui.preview_canvas, PREVIEW_RGB_WIDTH, PREVIEW_RGB_HEIGHT);
        lv::lv_obj_add_flag(ui.preview_canvas, lv::lv_obj_flag_t_LV_OBJ_FLAG_HIDDEN);
        lv::lv_obj_add_flag(ui.preview_canvas, lv::lv_obj_flag_t_LV_OBJ_FLAG_CLICKABLE);
        lv::lv_obj_add_event_cb(
            ui.preview_canvas,
            Some(preview_tap_event_callback),
            lv::lv_event_code_t_LV_EVENT_CLICKED,
            core::ptr::null_mut(),
        );

        ui.preview_placeholder = create_label(
            ui.preview_frame,
            "PREVIEW OFF\nTAP TO PREVIEW",
            font_20(),
            COLOR_TEXT_MUTED,
        );
        lv::lv_obj_align(ui.preview_placeholder, lv::lv_align_t_LV_ALIGN_CENTER, 0, 0);
        lv::lv_obj_set_style_text_align(
            ui.preview_placeholder,
            lv::lv_text_align_t_LV_TEXT_ALIGN_CENTER,
            PART_MAIN,
        );
        lv::lv_obj_add_flag(
            ui.preview_placeholder,
            lv::lv_obj_flag_t_LV_OBJ_FLAG_CLICKABLE,
        );
        lv::lv_obj_add_event_cb(
            ui.preview_placeholder,
            Some(preview_tap_event_callback),
            lv::lv_event_code_t_LV_EVENT_CLICKED,
            core::ptr::null_mut(),
        );

        let preview_caption = create_label(
            screen,
            "PREVIEW 320x240 - TAP TO TOGGLE",
            font_14(),
            COLOR_TEXT_MUTED,
        );
        lv::lv_obj_set_pos(preview_caption, 18, PREVIEW_CAPTION_Y);

        // プレビュー右側のマイクとカメラのミュート。
        let (button, label) = create_mute_button(
            screen,
            MICROPHONE_MUTE_BUTTON_X,
            MUTE_BUTTON_Y,
            "MIC: ON",
            Some(microphone_mute_button_event_callback),
        );
        ui.microphone_mute_button = button;
        ui.microphone_mute_button_label = label;
        let (button, label) = create_mute_button(
            screen,
            CAMERA_MUTE_BUTTON_X,
            MUTE_BUTTON_Y + MUTE_BUTTON_HEIGHT + MUTE_BUTTON_GAP,
            "CAM: ON",
            Some(camera_mute_button_event_callback),
        );
        ui.camera_mute_button = button;
        ui.camera_mute_button_label = label;
        let (button, label) = create_mute_button(
            screen,
            CAMERA_MUTE_BUTTON_X,
            MUTE_BUTTON_Y + (MUTE_BUTTON_HEIGHT + MUTE_BUTTON_GAP) * 2,
            "AF: ON",
            Some(autofocus_button_event_callback),
        );
        ui.autofocus_button = button;
        ui.autofocus_button_label = label;

        // 画面下部に主要な統計カードを 2 列 x 3 行で表示する。
        for (slot, card_index) in VISIBLE_STAT_CARDS.iter().enumerate() {
            let column = (slot % 2) as i32;
            let row = (slot / 2) as i32;
            let x = STAT_GRID_X + column * (STAT_CARD_WIDTH + STAT_CARD_GAP_X);
            let y = STAT_GRID_Y + row * (STAT_CARD_HEIGHT + STAT_CARD_GAP_Y);
            let card = create_card(screen, x, y, STAT_CARD_WIDTH, STAT_CARD_HEIGHT);

            let card_title_label = create_label(
                card,
                STAT_CARD_DEFINITIONS[*card_index].title,
                font_14(),
                COLOR_TEXT_MUTED,
            );
            lv::lv_obj_set_pos(card_title_label, 8, 0);

            ui.stat_value_labels[*card_index] = create_label(
                card,
                STAT_CARD_DEFINITIONS[*card_index].initial_value,
                font_14(),
                COLOR_TEXT_PRIMARY,
            );
            lv::lv_obj_set_pos(ui.stat_value_labels[*card_index], 8, 15);
        }

        // 接続先の URI と Track Namespace は画面を下へスクロールすると見える。
        let uri_card = create_card(
            screen,
            ENDPOINT_CARD_X,
            ENDPOINT_CARD_Y,
            ENDPOINT_CARD_WIDTH,
            ENDPOINT_CARD_HEIGHT,
        );
        lv::lv_obj_add_flag(uri_card, lv::lv_obj_flag_t_LV_OBJ_FLAG_CLICKABLE);
        ui.uri_label = create_label(uri_card, "", font_14(), COLOR_TEXT_PRIMARY);
        lv::lv_obj_set_pos(ui.uri_label, 10, 2);
        lv::lv_obj_set_size(
            ui.uri_label,
            ENDPOINT_CARD_WIDTH - 20 - 104,
            ENDPOINT_CARD_HEIGHT - 6,
        );
        lv::lv_label_set_long_mode(
            ui.uri_label,
            lv::lv_label_long_mode_t_LV_LABEL_LONG_MODE_CLIP,
        );
        lv::lv_obj_add_event_cb(
            uri_card,
            Some(uri_card_event_callback),
            lv::lv_event_code_t_LV_EVENT_CLICKED,
            core::ptr::null_mut(),
        );
        build_cat_button(uri_card, &mut ui);

        let namespace_card = create_card(
            screen,
            ENDPOINT_CARD_X,
            NAMESPACE_CARD_Y,
            ENDPOINT_CARD_WIDTH,
            ENDPOINT_CARD_HEIGHT,
        );
        lv::lv_obj_add_flag(namespace_card, lv::lv_obj_flag_t_LV_OBJ_FLAG_CLICKABLE);
        ui.namespace_label = create_label(namespace_card, "", font_14(), COLOR_TEXT_PRIMARY);
        lv::lv_obj_set_pos(ui.namespace_label, 10, 2);
        lv::lv_obj_set_size(
            ui.namespace_label,
            ENDPOINT_CARD_WIDTH - 20,
            ENDPOINT_CARD_HEIGHT - 6,
        );
        lv::lv_label_set_long_mode(
            ui.namespace_label,
            lv::lv_label_long_mode_t_LV_LABEL_LONG_MODE_CLIP,
        );
        lv::lv_obj_add_event_cb(
            namespace_card,
            Some(namespace_card_event_callback),
            lv::lv_event_code_t_LV_EVENT_CLICKED,
            core::ptr::null_mut(),
        );

        // H.264 の設定を 1 行で表示する。
        ui.h264_footer_label =
            create_label(screen, "H.264 settings", font_14(), COLOR_TEXT_SECONDARY);
        lv::lv_obj_set_pos(ui.h264_footer_label, H264_FOOTER_X, H264_FOOTER_Y);
        lv::lv_obj_set_width(ui.h264_footer_label, H264_FOOTER_WIDTH);
        lv::lv_label_set_long_mode(
            ui.h264_footer_label,
            lv::lv_label_long_mode_t_LV_LABEL_LONG_MODE_CLIP,
        );

        // 画面のスクロール範囲を広げるための透明なスペーサー。
        let spacer = lv::lv_obj_create(screen);
        lv::lv_obj_set_pos(spacer, 0, 620);
        lv::lv_obj_set_size(spacer, 1, 1);
        lv::lv_obj_set_style_bg_opa(spacer, OPA_TRANSP, PART_MAIN);
        lv::lv_obj_set_style_border_width(spacer, 0, PART_MAIN);
        lv::lv_obj_set_style_pad_all(spacer, 0, PART_MAIN);
        lv::lv_obj_set_scrollable(spacer, false);

        build_cat_modal(screen, &mut ui);
    }

    let publish_requested = shared().publish_requested;
    let preview_user_enabled = preview().user_enabled;
    drop(ui);

    update_uri_label();
    update_namespace_label();
    update_publish_button(publish_requested);
    update_preview_display(preview_user_enabled);
}
