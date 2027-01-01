//! 統計カード・ヘッダー・チャート・フッターの表示更新と、250 ms ごとのタイマー処理

use super::*;

/// µs を小数第 1 位の ms にする
pub(super) fn format_average_ms(average_us: u32) -> String {
    let tenths_of_ms = (u64::from(average_us) + 50) / 100;
    format!("{}.{} ms", tenths_of_ms / 10, tenths_of_ms % 10)
}

/// バイト数を KB / MB の文字列にする
pub(super) fn format_total_bytes(bytes_total: u64) -> String {
    const KIBIBYTE: u64 = 1024;
    const MEBIBYTE: u64 = 1024 * 1024;

    if bytes_total < MEBIBYTE {
        return format!("{} KB", bytes_total / KIBIBYTE);
    }

    let tenths_of_mb = (bytes_total * 10 + (MEBIBYTE / 2)) / MEBIBYTE;
    format!("{}.{} MB", tenths_of_mb / 10, tenths_of_mb % 10)
}

pub(super) fn update_audio_stat_cards(stats: &AudioStatsSnapshot) {
    let ui = ui();
    set_label_text(
        ui.stat_value_labels[STAT_CARD_OPUS_PACKET_RATE],
        &format!("{}.{:02} pps", stats.pps_x100 / 100, stats.pps_x100 % 100),
    );
    set_label_text(
        ui.stat_value_labels[STAT_CARD_OPUS_BITRATE],
        &format!("{} kbps", stats.bitrate_kbps),
    );
    set_label_text(
        ui.stat_value_labels[STAT_CARD_OPUS_ENCODE],
        &format_average_ms(stats.encode_avg_us),
    );
    set_label_text(
        ui.stat_value_labels[STAT_CARD_OPUS_SEND],
        &format_average_ms(stats.send_avg_us),
    );
    set_label_text(
        ui.stat_value_labels[STAT_CARD_OPUS_QUEUE],
        &format_average_ms(stats.queue_avg_us),
    );
    set_label_text(
        ui.stat_value_labels[STAT_CARD_OPUS_SENT_TOTAL],
        &format_total_bytes(stats.bytes_total),
    );
    set_label_text(
        ui.stat_sub_labels[STAT_CARD_OPUS_SENT_TOTAL],
        &format!("{} frames", stats.frames_total),
    );
}

pub(super) fn update_stat_cards(stats: &StatsSnapshot) {
    let ui = ui();
    set_label_text(
        ui.stat_value_labels[STAT_CARD_H264_FPS],
        &format!("{}.{:02}", stats.fps_x100 / 100, stats.fps_x100 % 100),
    );
    set_label_text(
        ui.stat_value_labels[STAT_CARD_H264_BITRATE],
        &format!("{} kbps", stats.bitrate_kbps),
    );
    set_label_text(
        ui.stat_sub_labels[STAT_CARD_H264_BITRATE],
        &format!(
            "SENT {} / {} frames",
            format_total_bytes(stats.bytes_total),
            stats.frames_total
        ),
    );
    set_label_text(
        ui.stat_value_labels[STAT_CARD_H264_ENCODE],
        &format_average_ms(stats.encode_avg_us),
    );
    set_label_text(
        ui.stat_value_labels[STAT_CARD_H264_SEND],
        &format_average_ms(stats.send_avg_us),
    );
    set_label_text(
        ui.stat_sub_labels[STAT_CARD_H264_SEND],
        &format!("CAPTURE {}", format_average_ms(stats.capture_wait_avg_us)),
    );
    set_label_text(
        ui.stat_value_labels[STAT_CARD_H264_QUEUE],
        &format_average_ms(stats.queue_avg_us),
    );
    set_label_text(
        ui.stat_value_labels[STAT_CARD_H264_TARGET],
        &format!(
            "{}.{:02} Mbps",
            stats.target_kbps / 1000,
            (stats.target_kbps % 1000) / 10
        ),
    );
    let bwe_text = match stats.bwe_kbps {
        Some(kbps) => format!("{}.{:02}", kbps / 1000, (kbps % 1000) / 10),
        None => "--".to_owned(),
    };
    if stats.fallback_active != 0 {
        set_label_text(
            ui.stat_sub_labels[STAT_CARD_H264_TARGET],
            &format!("FB {}M BWE {}M", stats.fallback_kbps / 1000, bwe_text),
        );
        unsafe {
            lv::lv_obj_set_style_text_color(
                ui.stat_value_labels[STAT_CARD_H264_TARGET],
                lv::lv_color_hex(COLOR_WARNING),
                PART_MAIN,
            );
            lv::lv_obj_set_style_text_color(
                ui.stat_sub_labels[STAT_CARD_H264_TARGET],
                lv::lv_color_hex(COLOR_WARNING),
                PART_MAIN,
            );
        }
    } else {
        set_label_text(
            ui.stat_sub_labels[STAT_CARD_H264_TARGET],
            &format!("BWE {} Mbps", bwe_text),
        );
        unsafe {
            lv::lv_obj_set_style_text_color(
                ui.stat_value_labels[STAT_CARD_H264_TARGET],
                lv::lv_color_hex(COLOR_TEXT_PRIMARY),
                PART_MAIN,
            );
            lv::lv_obj_set_style_text_color(
                ui.stat_sub_labels[STAT_CARD_H264_TARGET],
                lv::lv_color_hex(COLOR_TEXT_MUTED),
                PART_MAIN,
            );
        }
    }
    set_label_text(
        ui.stat_value_labels[STAT_CARD_HEAP_FREE],
        &format!("{} KB", stats.heap_internal_free_kb),
    );
    set_label_text(
        ui.stat_sub_labels[STAT_CARD_HEAP_FREE],
        &format!("PSRAM {} MB", stats.heap_psram_free_kb / 1024),
    );
    set_label_text(
        ui.stat_value_labels[STAT_CARD_NETWORK_IP],
        &format!("{}", std::net::Ipv4Addr::from(stats.network_ipv4)),
    );
}

pub(super) fn codec_string(codec: &[u8; 16]) -> String {
    let end = codec.iter().position(|&c| c == 0).unwrap_or(codec.len());
    String::from_utf8_lossy(&codec[..end]).into_owned()
}

pub(super) fn update_h264_footer(stats: &StatsSnapshot) {
    let ui = ui();
    if ui.h264_footer_label.is_null() {
        return;
    }
    let codec = codec_string(&stats.codec);
    let codec = if codec.is_empty() { "unknown" } else { &codec };
    let fps = if stats.video_fps > 0 {
        stats.video_fps
    } else {
        1
    };
    let gop_ms = stats.video_gop * 1000 / fps;
    let text = format!(
        "H.264 {} | {}x{} | {} fps | GOP {} ({}.{} s) | QP {}-{} | TARGET {}.{:02} Mbps | FALLBACK {}.{:02} Mbps @ SEND > {} ms",
        codec,
        stats.video_width,
        stats.video_height,
        stats.video_fps,
        stats.video_gop,
        gop_ms / 1000,
        (gop_ms % 1000) / 100,
        stats.video_qp_min,
        stats.video_qp_max,
        stats.video_target_kbps / 1000,
        (stats.video_target_kbps % 1000) / 10,
        stats.fallback_kbps / 1000,
        (stats.fallback_kbps % 1000) / 10,
        stats.fallback_send_us / 1000
    );
    set_label_text(ui.h264_footer_label, &text);
}

pub(super) fn update_header(stats: &StatsSnapshot, state: UiState) {
    let ui = ui();
    set_label_text(
        ui.uptime_label,
        &format!(
            "UP {:02}:{:02}:{:02}",
            stats.uptime_s / 3600,
            (stats.uptime_s / 60) % 60,
            stats.uptime_s % 60
        ),
    );
    let (state_text, state_color_hex) = match state {
        STATE_CONNECTING => ("CONNECTING", COLOR_STATE_CONNECTING),
        STATE_PUBLISHING => ("PUBLISHING", COLOR_STATE_PUBLISHING),
        STATE_ERROR => ("ERROR", COLOR_STATE_ERROR),
        STATE_STOPPED => ("STOPPED", COLOR_STATE_STOPPED),
        STATE_NO_CAMERA => ("NO CAMERA", COLOR_STATE_NO_CAMERA),
        _ => ("STARTING", COLOR_STATE_STARTING),
    };
    set_label_text(ui.state_pill_label, state_text);
    unsafe {
        lv::lv_obj_set_style_bg_color(
            ui.state_pill_label,
            lv::lv_color_hex(state_color_hex),
            PART_MAIN,
        );
    }
}

pub(super) fn update_charts(stats: &StatsSnapshot) {
    let ui = ui();
    let fps = stats.fps_x100 / 100;
    let fps_value = fps.min(CHART_FPS_MAX as u32) as i32;
    let bitrate_value = stats.bitrate_kbps.min(CHART_BITRATE_MAX) as i32;
    if !ui.fps_series.is_null() {
        unsafe { lv::lv_chart_set_next_value(ui.fps_chart, ui.fps_series, fps_value) };
    }
    if !ui.bitrate_series.is_null() {
        unsafe { lv::lv_chart_set_next_value(ui.bitrate_chart, ui.bitrate_series, bitrate_value) };
    }
}

pub(super) unsafe extern "C" fn update_timer_callback(_timer: *mut lv::lv_timer_t) {
    let (
        stats,
        state,
        publish_requested,
        stats_updates,
        preview_commits,
        camera_muted,
        microphone_muted,
        autofocus_enabled,
        audio_stats,
        audio_waveform_updates,
        audio_waveform,
    ) = {
        let shared = shared();
        (
            shared.stats.clone(),
            shared.state,
            shared.publish_requested,
            shared.stats_updates,
            shared.preview_commits,
            shared.camera_muted,
            shared.microphone_muted,
            shared.autofocus_enabled,
            shared.audio_stats,
            shared.audio_waveform_updates,
            shared.audio_waveform,
        )
    };

    update_header(&stats, state);
    let charts_enabled = publish_requested && state == STATE_PUBLISHING;

    let (
        publish_changed,
        camera_changed,
        microphone_changed,
        autofocus_changed,
        camera_button,
        camera_label,
        microphone_button,
        microphone_label,
        autofocus_button,
        autofocus_label,
    ) = {
        let widgets = ui();
        (
            publish_requested != widgets.publish_button_shown_requested,
            camera_muted != widgets.camera_muted_shown,
            microphone_muted != widgets.microphone_muted_shown,
            autofocus_enabled != widgets.autofocus_enabled_shown,
            widgets.camera_mute_button,
            widgets.camera_mute_button_label,
            widgets.microphone_mute_button,
            widgets.microphone_mute_button_label,
            widgets.autofocus_button,
            widgets.autofocus_button_label,
        )
    };
    if publish_changed {
        update_publish_button(publish_requested);
    }
    if camera_changed {
        ui().camera_muted_shown = camera_muted;
        update_mute_button(camera_button, camera_label, "CAM", camera_muted);
        let preview_enabled = preview().user_enabled;
        update_preview_display(preview_enabled);
    }
    if microphone_changed {
        ui().microphone_muted_shown = microphone_muted;
        update_mute_button(microphone_button, microphone_label, "MIC", microphone_muted);
    }
    if autofocus_changed {
        ui().autofocus_enabled_shown = autofocus_enabled;
        update_autofocus_button(autofocus_button, autofocus_label, autofocus_enabled);
    }
    update_stat_cards(&stats);
    update_audio_stat_cards(&audio_stats);
    update_h264_footer(&stats);

    if audio_stats.bitrate_kbps != ui().audio_bitrate_kbps_shown {
        let title_label = {
            let mut widgets = ui();
            widgets.audio_bitrate_kbps_shown = audio_stats.bitrate_kbps;
            widgets.audio_chart_title_label
        };
        set_label_text(
            title_label,
            &format!("OPUS {} kbps", audio_stats.bitrate_kbps),
        );
    }
    if charts_enabled && audio_waveform_updates != ui().audio_waveform_updates_shown {
        let mut widgets = ui();
        widgets.audio_waveform_updates_shown = audio_waveform_updates;
        for (index, value) in audio_waveform.iter().enumerate() {
            widgets.audio_waveform_points[index] = i32::from(*value);
        }
        let (chart, series) = (widgets.audio_chart, widgets.audio_series);
        if !chart.is_null() && !series.is_null() {
            unsafe {
                lv::lv_chart_set_series_ext_y_array(
                    chart,
                    series,
                    widgets.audio_waveform_points.as_mut_ptr(),
                );
                lv::lv_chart_refresh(chart);
            }
        }
    }

    let tick = {
        let mut widgets = ui();
        widgets.update_tick_count = widgets.update_tick_count.wrapping_add(1);
        widgets.update_tick_count
    };
    if charts_enabled && tick % CHART_TICKS_PER_SECOND == 0 {
        update_charts(&stats);
    }
    if tick >= LOG_INTERVAL_TICKS {
        ui().update_tick_count = 0;
        let (convert_avg_us, render_avg_us) = {
            let mut preview = preview();
            let convert = preview
                .convert_total_us
                .checked_div(preview.convert_count)
                .unwrap_or(0);
            let render = preview
                .render_total_us
                .checked_div(preview.render_count)
                .unwrap_or(0);
            preview.convert_total_us = 0;
            preview.convert_count = 0;
            preview.render_total_us = 0;
            preview.render_count = 0;
            (convert, render)
        };
        log::info!(
            "ui: stats_updates={} preview_commits={} preview_convert_us={} preview_render_us={}",
            stats_updates,
            preview_commits,
            convert_avg_us,
            render_avg_us
        );
    }
}
