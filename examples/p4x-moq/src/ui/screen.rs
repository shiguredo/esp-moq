//! 1024x600 の画面を組み立てる (ヘッダー、接続先、ボタン、プレビュー枠、チャート、統計カード)

use super::*;

pub(super) unsafe fn build_screen(screen: *mut lv::lv_obj_t) {
    let mut ui = ui();
    unsafe {
        lv::lv_obj_set_style_bg_color(screen, lv::lv_color_hex(COLOR_BACKGROUND), PART_MAIN);
        lv::lv_obj_set_style_bg_opa(screen, OPA_COVER, PART_MAIN);
        lv::lv_obj_set_style_pad_all(screen, 0, PART_MAIN);
        lv::lv_obj_set_scrollable(screen, false);

        // ヘッダー左側のタイトルとサブタイトル。
        let title_label = create_label(screen, "p4x-moq", font_28(), COLOR_ACCENT);
        lv::lv_obj_set_pos(title_label, 32, 12);
        let subtitle_label = create_label(
            screen,
            "ESP32-P4X-Function-EV-Board / OPUS + H.264",
            font_14(),
            COLOR_TEXT_MUTED,
        );
        lv::lv_obj_set_pos(subtitle_label, 34, 52);

        // ヘッダー右側の稼働時間と状態ピル。
        ui.uptime_label = create_label(screen, "UP 00:00:00", font_14(), COLOR_TEXT_SECONDARY);
        lv::lv_obj_set_size(ui.uptime_label, UPTIME_LABEL_WIDTH, 20);
        lv::lv_obj_set_style_text_align(
            ui.uptime_label,
            lv::lv_text_align_t_LV_TEXT_ALIGN_RIGHT,
            PART_MAIN,
        );
        lv::lv_obj_align(ui.uptime_label, lv::lv_align_t_LV_ALIGN_TOP_RIGHT, -32, 14);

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
            -32,
            44,
        );

        // 配信映像の入力元を切り替えるボタン。
        let source_button = lv::lv_button_create(screen);
        lv::lv_obj_set_pos(source_button, SOURCE_BUTTON_X, SOURCE_BUTTON_Y);
        lv::lv_obj_set_size(source_button, SOURCE_BUTTON_WIDTH, SOURCE_BUTTON_HEIGHT);
        lv::lv_obj_set_style_bg_color(
            source_button,
            lv::lv_color_hex(COLOR_CARD_BACKGROUND),
            PART_MAIN,
        );
        lv::lv_obj_set_style_bg_opa(source_button, OPA_COVER, PART_MAIN);
        lv::lv_obj_set_style_border_color(source_button, lv::lv_color_hex(COLOR_ACCENT), PART_MAIN);
        lv::lv_obj_set_style_border_width(source_button, 1, PART_MAIN);
        lv::lv_obj_set_style_radius(source_button, SOURCE_BUTTON_HEIGHT / 2, PART_MAIN);
        lv::lv_obj_set_style_shadow_width(source_button, 0, PART_MAIN);
        lv::lv_obj_set_style_pad_all(source_button, 0, PART_MAIN);
        ui.source_button_label = create_label(
            source_button,
            "SOURCE: CAMERA",
            font_14(),
            COLOR_TEXT_PRIMARY,
        );
        lv::lv_obj_center(ui.source_button_label);
        lv::lv_obj_add_event_cb(
            source_button,
            Some(source_button_event_callback),
            lv::lv_event_code_t_LV_EVENT_CLICKED,
            core::ptr::null_mut(),
        );

        // マイクとカメラのミュート。
        let (button, label) = create_mute_button(
            screen,
            MICROPHONE_MUTE_BUTTON_X,
            "MIC: ON",
            Some(microphone_mute_button_event_callback),
        );
        ui.microphone_mute_button = button;
        ui.microphone_mute_button_label = label;
        let (button, label) = create_mute_button(
            screen,
            CAMERA_MUTE_BUTTON_X,
            "CAM: ON",
            Some(camera_mute_button_event_callback),
        );
        ui.camera_mute_button = button;
        ui.camera_mute_button_label = label;

        // ヘッダーと本文を分ける細い罫線。
        let divider = lv::lv_obj_create(screen);
        lv::lv_obj_set_pos(divider, 32, HEADER_DIVIDER_Y);
        lv::lv_obj_set_size(divider, SCREEN_WIDTH - 64, 1);
        lv::lv_obj_set_style_bg_color(divider, lv::lv_color_hex(COLOR_CARD_BORDER), PART_MAIN);
        lv::lv_obj_set_style_bg_opa(divider, OPA_COVER, PART_MAIN);
        lv::lv_obj_set_style_border_width(divider, 0, PART_MAIN);
        lv::lv_obj_set_style_radius(divider, 0, PART_MAIN);
        lv::lv_obj_set_style_pad_all(divider, 0, PART_MAIN);
        lv::lv_obj_set_scrollable(divider, false);

        // 接続先の URI と Track Namespace。
        let uri_card = create_card(
            screen,
            ENDPOINT_CARD_X,
            ENDPOINT_CARD_Y,
            ENDPOINT_CARD_WIDTH,
            ENDPOINT_CARD_HEIGHT,
        );
        lv::lv_obj_add_flag(uri_card, lv::lv_obj_flag_t_LV_OBJ_FLAG_CLICKABLE);
        ui.uri_label = create_label(uri_card, "", font_20(), COLOR_TEXT_PRIMARY);
        lv::lv_obj_set_pos(ui.uri_label, 14, 6);
        lv::lv_obj_set_size(
            ui.uri_label,
            ENDPOINT_CARD_WIDTH - 28 - 104,
            ENDPOINT_CARD_HEIGHT - 10,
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
        ui.namespace_label = create_label(namespace_card, "", font_20(), COLOR_TEXT_PRIMARY);
        lv::lv_obj_set_pos(ui.namespace_label, 14, 6);
        lv::lv_obj_set_size(
            ui.namespace_label,
            ENDPOINT_CARD_WIDTH - 28,
            ENDPOINT_CARD_HEIGHT - 10,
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
        lv::lv_obj_set_style_radius(publish_button, 16, PART_MAIN);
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

        // プレビュー枠。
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
            "PREVIEW 320x180 - TAP TO TOGGLE",
            font_14(),
            COLOR_TEXT_MUTED,
        );
        lv::lv_obj_set_pos(preview_caption, 34, PREVIEW_CAPTION_Y);

        // 左下のチャート。
        let (chart, series, title_label) = create_chart_card(
            screen,
            PREVIEW_X,
            "OPUS 0 kbps",
            COLOR_CHART_AUDIO,
            -AUDIO_WAVEFORM_RANGE,
            AUDIO_WAVEFORM_RANGE,
        );
        ui.audio_chart = chart;
        ui.audio_series = series;
        ui.audio_chart_title_label = title_label;
        let (chart, series, _) = create_chart_card(
            screen,
            PREVIEW_X + CHART_CARD_WIDTH + CHART_CARD_GAP,
            "H.264 FPS",
            COLOR_CHART_FPS,
            0,
            CHART_FPS_MAX,
        );
        ui.fps_chart = chart;
        ui.fps_series = series;
        let (chart, series, _) = create_chart_card(
            screen,
            PREVIEW_X + (CHART_CARD_WIDTH + CHART_CARD_GAP) * 2,
            "H.264 BITRATE (kbps)",
            COLOR_CHART_BITRATE,
            0,
            CHART_BITRATE_MAX as i32,
        );
        ui.bitrate_chart = chart;
        ui.bitrate_series = series;

        // 画面下部に H.264 の設定を 1 行で表示する。
        ui.h264_footer_label =
            create_label(screen, "H.264 settings", font_14(), COLOR_TEXT_SECONDARY);
        lv::lv_obj_set_pos(ui.h264_footer_label, H264_FOOTER_X, H264_FOOTER_Y);
        lv::lv_obj_set_width(ui.h264_footer_label, H264_FOOTER_WIDTH);
        lv::lv_label_set_long_mode(
            ui.h264_footer_label,
            lv::lv_label_long_mode_t_LV_LABEL_LONG_MODE_CLIP,
        );

        // 右側の統計カードを 2 列 x 7 行で並べる。
        for index in 0..STAT_CARD_COUNT {
            let column = (index % 2) as i32;
            let row = (index / 2) as i32;
            let x = STAT_GRID_X + column * (STAT_CARD_WIDTH + STAT_CARD_GAP_X);
            let y = STAT_GRID_Y + row * (STAT_CARD_HEIGHT + STAT_CARD_GAP_Y);
            let card = create_card(screen, x, y, STAT_CARD_WIDTH, STAT_CARD_HEIGHT);

            let card_title_label = create_label(
                card,
                STAT_CARD_DEFINITIONS[index].title,
                font_14(),
                COLOR_TEXT_MUTED,
            );
            lv::lv_obj_set_pos(card_title_label, 14, 4);

            ui.stat_value_labels[index] = create_label(
                card,
                STAT_CARD_DEFINITIONS[index].initial_value,
                font_20(),
                COLOR_TEXT_PRIMARY,
            );
            lv::lv_obj_set_pos(ui.stat_value_labels[index], 14, 20);

            ui.stat_sub_labels[index] = create_label(
                card,
                STAT_CARD_DEFINITIONS[index].initial_sub,
                font_14(),
                COLOR_TEXT_MUTED,
            );
            lv::lv_obj_set_pos(ui.stat_sub_labels[index], 14, 46);
        }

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
