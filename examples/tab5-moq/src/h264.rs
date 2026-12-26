//! esp_h264 が出力する Annex B のビットストリームを LOC/MSF 用の AVCC へ変換する
//!
//! LOC の `VIDEO_CONFIG` には H.264 の AVCDecoderConfigurationRecord (avcC) を載せ、
//! Object の payload は 4 バイトの長さ前置きで NAL ユニットを並べる。

use esp_h264::encoder::FrameType;

/// 1 フレーム分の H.264 アクセスユニットを AVCC 形式へ変換した結果
pub struct ConvertedFrame {
    /// SUBGROUP_OBJECT の payload に書く AVCC 形式のアクセスユニット
    pub payload: Vec<u8>,
    /// このフレームが IDR を含むキーフレームか
    pub is_keyframe: bool,
}

/// Annex B の H.264 ビットストリームをフレームごとに AVCC へ変換する
#[derive(Default)]
pub struct H264Converter {
    /// 検出した SPS のリスト
    sps_list: Vec<Vec<u8>>,
    /// 検出した PPS のリスト
    pps_list: Vec<Vec<u8>>,
    /// 検出した SPS / PPS から組み立てた avcC
    avc_config: Option<Vec<u8>>,
    /// カタログの codec 文字列
    codec: Option<String>,
}

impl H264Converter {
    /// 状態を持たない変換器を作る
    pub fn new() -> Self {
        Self::default()
    }

    /// 検出した SPS から作った RFC 6381 形式の codec 文字列を返す
    pub fn codec(&self) -> Option<&str> {
        self.codec.as_deref()
    }

    /// 検出した SPS / PPS から作った avcC を返す
    pub fn avc_config(&self) -> Option<&[u8]> {
        self.avc_config.as_deref()
    }

    /// Annex B の 1 アクセスユニットを AVCC 形式へ変換する
    pub fn convert(
        &mut self,
        data: &[u8],
        frame_type: FrameType,
    ) -> Result<ConvertedFrame, String> {
        let mut has_nal = false;
        let mut contains_idr = false;
        let mut new_sps = Vec::new();
        let mut new_pps = Vec::new();
        let mut payload = Vec::with_capacity(data.len());
        for nal in annex_b_nals(data) {
            has_nal = true;
            let nal_type = nal[0] & 0x1f;
            match nal_type {
                5 => {
                    contains_idr = true;
                    append_nal(&mut payload, nal)?;
                }
                7 => new_sps.push(apply_bitstream_restriction(nal)?),
                8 => new_pps.push(nal.to_vec()),
                _ => append_nal(&mut payload, nal)?,
            }
        }
        if !has_nal {
            return Err("H.264 frame contains no NAL unit".to_owned());
        }

        let mut updated_config = false;
        if !new_sps.is_empty() {
            self.sps_list = new_sps;
            updated_config = true;
        }
        if !new_pps.is_empty() {
            self.pps_list = new_pps;
            updated_config = true;
        }
        if updated_config {
            let Some(sps) = self.sps_list.first() else {
                return Err("H.264 frame contains PPS without SPS".to_owned());
            };
            if sps.len() < 4 {
                return Err("H.264 SPS is too short".to_owned());
            }
            self.codec = Some(format!("avc1.{:02X}{:02X}{:02X}", sps[1], sps[2], sps[3]));
            self.avc_config = Some(build_avc_config(&self.sps_list, &self.pps_list)?);
        }
        if self.avc_config.is_none() {
            return Err("H.264 frame has no SPS/PPS yet".to_owned());
        }

        let is_keyframe = frame_type.is_keyframe() || contains_idr;
        if payload.is_empty() {
            return Err("H.264 frame has no VCL NAL unit".to_owned());
        }

        Ok(ConvertedFrame {
            payload,
            is_keyframe,
        })
    }
}

/// AVCC の長さ前置き付きで NAL ユニットをペイロードへ追加する
fn append_nal(payload: &mut Vec<u8>, nal: &[u8]) -> Result<(), String> {
    let length = u32::try_from(nal.len()).map_err(|_| "H.264 NAL unit is too large".to_owned())?;
    payload.extend_from_slice(&length.to_be_bytes());
    payload.extend_from_slice(nal);
    Ok(())
}

/// SPS の VUI に bitstream_restriction を追加し、並べ替え待ちを 0 にする
///
/// esp_h264 の Baseline SPS は `bitstream_restriction_flag=0` のため、
/// `max_num_reorder_frames` が未指定になる。macOS の VideoToolbox はこれを
/// 受け取ると出力を複数フレーム保留する。エンコーダーは B フレームを出さない
/// Baseline なので、`max_num_reorder_frames=0` を明示して即時出力させる。
fn apply_bitstream_restriction(sps: &[u8]) -> Result<Vec<u8>, String> {
    if sps.len() < 4 || sps[0] & 0x1f != 7 {
        return Err("invalid H.264 SPS NAL unit".to_owned());
    }
    // esp_h264 は Constrained Baseline (profile_idc=66) を出力する
    if sps[1] != 66 {
        return Err(format!(
            "unsupported H.264 SPS profile for bitstream restriction: {}",
            sps[1]
        ));
    }
    let rbsp = nal_to_rbsp(&sps[1..])?;
    let mut reader = BitReader::new(&rbsp);
    reader.read_bits(8)?; // profile_idc
    reader.read_bits(8)?; // constraint flags
    reader.read_bits(8)?; // level_idc
    reader.read_ue()?; // seq_parameter_set_id
    reader.read_ue()?; // log2_max_frame_num_minus4
    let pic_order_cnt_type = reader.read_ue()?;
    match pic_order_cnt_type {
        0 => {
            reader.read_ue()?;
        }
        1 => {
            reader.read_bits(1)?; // delta_pic_order_always_zero_flag
            reader.read_ue()?; // offset_for_non_ref_pic
            reader.read_ue()?; // offset_for_top_to_bottom_field
            for _ in 0..reader.read_ue()? {
                reader.read_ue()?;
            }
        }
        2 => {}
        other => {
            return Err(format!("unsupported H.264 SPS pic_order_cnt_type: {other}"));
        }
    }
    reader.read_ue()?; // max_num_ref_frames
    reader.read_bits(1)?; // gaps_in_frame_num_value_allowed_flag
    reader.read_ue()?; // pic_width_in_mbs_minus1
    reader.read_ue()?; // pic_height_in_map_units_minus1
    let frame_mbs_only_flag = reader.read_bits(1)?;
    if frame_mbs_only_flag == 0 {
        reader.read_bits(1)?; // mb_adaptive_frame_field_flag
    }
    reader.read_bits(1)?; // direct_8x8_inference_flag
    if reader.read_bits(1)? == 1 {
        for _ in 0..4 {
            reader.read_ue()?; // frame crop offsets
        }
    }
    if reader.read_bits(1)? == 0 {
        return Err("H.264 SPS has no VUI timing information".to_owned());
    }

    // VUI parameters
    if reader.read_bits(1)? == 1 {
        let aspect_ratio_idc = reader.read_bits(8)?;
        if aspect_ratio_idc == 255 {
            reader.read_bits(16)?; // sar_width
            reader.read_bits(16)?; // sar_height
        }
    }
    if reader.read_bits(1)? == 1 {
        reader.read_bits(1)?; // overscan_appropriate_flag
    }
    if reader.read_bits(1)? == 1 {
        reader.read_bits(3)?; // video_format
        reader.read_bits(1)?; // video_full_range_flag
        if reader.read_bits(1)? == 1 {
            reader.read_bits(24)?; // colour primaries / transfer / matrix
        }
    }
    if reader.read_bits(1)? == 1 {
        reader.read_ue()?; // chroma_sample_loc_type_top_field
        reader.read_ue()?; // chroma_sample_loc_type_bottom_field
    }
    if reader.read_bits(1)? == 1 {
        reader.read_bits(32)?; // num_units_in_tick
        reader.read_bits(32)?; // time_scale
        reader.read_bits(1)?; // fixed_frame_rate_flag
    }
    if reader.read_bits(1)? == 1 || reader.read_bits(1)? == 1 {
        return Err("H.264 SPS with HRD parameters is not supported".to_owned());
    }
    reader.read_bits(1)?; // pic_struct_present_flag
    let restriction_flag_position = reader.bit_position();
    if reader.read_bits(1)? == 1 {
        // 既にビットストリーム制限があるなら、その値を変えない
        return Ok(sps.to_vec());
    }

    let mut bits: Vec<bool> = (0..restriction_flag_position)
        .map(|position| ((rbsp[position / 8] >> (7 - (position % 8))) & 1) != 0)
        .collect();
    bits.push(true); // bitstream_restriction_flag
    bits.push(true); // motion_vectors_over_pic_boundaries_flag
    // max_bytes_per_pic_denom / max_bits_per_mb_denom /
    // log2_max_mv_length_horizontal / log2_max_mv_length_vertical
    for value in [0u32; 4] {
        push_exp_golomb(&mut bits, value);
    }
    push_exp_golomb(&mut bits, 0); // max_num_reorder_frames
    push_exp_golomb(&mut bits, 1); // max_dec_frame_buffering
    bits.push(true); // rbsp_stop_one_bit
    while bits.len() % 8 != 0 {
        bits.push(false);
    }
    let mut restricted_rbsp = Vec::with_capacity(bits.len() / 8);
    for byte_bits in bits.chunks(8) {
        let mut byte = 0u8;
        for bit in byte_bits {
            byte = (byte << 1) | u8::from(*bit);
        }
        restricted_rbsp.push(byte);
    }
    let mut restricted_sps = Vec::with_capacity(sps.len() + 4);
    restricted_sps.push(sps[0]);
    restricted_sps.extend_from_slice(&rbsp_to_nal_payload(&restricted_rbsp));
    log::info!(
        "H.264 SPS: wrote VUI bitstream restriction max_num_reorder_frames=0, max_dec_frame_buffering=1"
    );
    Ok(restricted_sps)
}

/// Annex B の NAL からエミュレーションプリベンションバイトを除く
fn nal_to_rbsp(payload: &[u8]) -> Result<Vec<u8>, String> {
    let mut rbsp = Vec::with_capacity(payload.len());
    let mut zeros = 0usize;
    for &byte in payload {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        rbsp.push(byte);
        zeros = if byte == 0 { zeros + 1 } else { 0 };
    }
    Ok(rbsp)
}

/// RBSP にエミュレーションプリベンションバイトを入れる
fn rbsp_to_nal_payload(rbsp: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(rbsp.len() + 4);
    let mut zeros = 0usize;
    for &byte in rbsp {
        if zeros >= 2 && byte <= 3 {
            payload.push(3);
            zeros = 0;
        }
        payload.push(byte);
        zeros = if byte == 0 { zeros + 1 } else { 0 };
    }
    payload
}

/// 符号なし Exp-Golomb コードをビット列へ追加する
fn push_exp_golomb(bits: &mut Vec<bool>, value: u32) {
    let code = value + 1;
    let code_bits = 32 - code.leading_zeros();
    bits.extend(std::iter::repeat_n(false, code_bits as usize - 1));
    for shift in (0..code_bits).rev() {
        bits.push(((code >> shift) & 1) != 0);
    }
}

/// SPS のフィールドを読むためのビットリーダー
struct BitReader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    fn bit_position(&self) -> usize {
        self.position
    }

    fn read_bits(&mut self, count: u32) -> Result<u32, String> {
        let count = count as usize;
        if self.position + count > self.data.len() * 8 {
            return Err("H.264 SPS is truncated".to_owned());
        }
        let mut value = 0u32;
        for _ in 0..count {
            let byte = self.data[self.position / 8];
            value = (value << 1) | u32::from((byte >> (7 - (self.position % 8))) & 1);
            self.position += 1;
        }
        Ok(value)
    }

    fn read_ue(&mut self) -> Result<u32, String> {
        let mut leading_zeros = 0u32;
        while self.read_bits(1)? == 0 {
            leading_zeros += 1;
            if leading_zeros > 31 {
                return Err("H.264 SPS Exp-Golomb value is too large".to_owned());
            }
        }
        let suffix = if leading_zeros == 0 {
            0
        } else {
            self.read_bits(leading_zeros)?
        };
        Ok((1u32 << leading_zeros) - 1 + suffix)
    }
}

/// Annex B の開始コードで区切られた NAL ユニットを順に返す
///
/// NAL のリストを別の `Vec` に集めず、入力スライスを直接走査する。
struct AnnexBNals<'a> {
    data: &'a [u8],
    index: usize,
}

impl<'a> Iterator for AnnexBNals<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        while self.index + 2 < self.data.len() {
            if self.data[self.index] != 0
                || self.data[self.index + 1] != 0
                || self.data[self.index + 2] != 1
            {
                self.index += 1;
                continue;
            }
            let start = self.index + 3;
            let mut end = start;
            while end + 2 < self.data.len()
                && !(self.data[end] == 0 && self.data[end + 1] == 0 && self.data[end + 2] == 1)
            {
                end += 1;
            }
            if end + 2 >= self.data.len() {
                end = self.data.len();
            }
            // 4 バイトの開始コードの先頭の 0 を NAL の末尾に含めない
            while end > start && self.data[end - 1] == 0 {
                end -= 1;
            }
            self.index = end;
            if end > start {
                return Some(&self.data[start..end]);
            }
        }
        self.index = self.data.len();
        None
    }
}

/// Annex B の開始コードで区切られた NAL ユニットを返すイテレーターを作る
fn annex_b_nals(data: &[u8]) -> AnnexBNals<'_> {
    AnnexBNals { data, index: 0 }
}

/// SPS / PPS から AVCDecoderConfigurationRecord (avcC) を組み立てる
///
/// H.264 の AVCDecoderConfigurationRecord の可変長部分を、baseline / main profile で
/// 必要な range のみで構成する。SPS は 1 バイトの NAL ヘッダを含んだまま格納する。
fn build_avc_config(sps_list: &[Vec<u8>], pps_list: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    let sps = sps_list
        .first()
        .ok_or_else(|| "H.264 avcC requires an SPS".to_owned())?;
    if sps.len() < 4 {
        return Err("H.264 SPS is too short for avcC".to_owned());
    }
    if sps_list.len() > 31 || pps_list.is_empty() || pps_list.len() > 255 {
        return Err("unsupported H.264 SPS/PPS count".to_owned());
    }

    let mut config = Vec::new();
    config.push(1);
    config.push(sps[1]);
    config.push(sps[2]);
    config.push(sps[3]);
    config.push(0xff);
    config.push(0xe0 | sps_list.len() as u8);
    for sps in sps_list {
        let length =
            u16::try_from(sps.len()).map_err(|_| "H.264 SPS is too large for avcC".to_owned())?;
        config.extend_from_slice(&length.to_be_bytes());
        config.extend_from_slice(sps);
    }
    config.push(pps_list.len() as u8);
    for pps in pps_list {
        let length =
            u16::try_from(pps.len()).map_err(|_| "H.264 PPS is too large for avcC".to_owned())?;
        config.extend_from_slice(&length.to_be_bytes());
        config.extend_from_slice(&pps);
    }
    // High / High10 / High 4:2:2 / High 4:4:4 profile は追加の 4 バイトを持つ。
    // 8-bit 4:2:0 の SPS だけを扱うため、chroma_format=1 / bit_depth=8 を固定で書く。
    if matches!(sps[1], 100 | 110 | 122 | 144) {
        config.push(0xfc | 0x01);
        config.push(0xf8);
        config.push(0xf8);
        config.push(0x00);
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    #[test]
    fn annex_b_nals_handles_three_and_four_byte_start_codes() {
        let data = [
            0, 0, 0, 1, 0x67, 0x42, 0, 0, 1, 0x68, 0xce, 0, 0, 0, 1, 0x65,
        ];
        let nals = super::annex_b_nals(&data).collect::<Vec<_>>();
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0], &[0x67, 0x42]);
        assert_eq!(nals[1], &[0x68, 0xce]);
        assert_eq!(nals[2], &[0x65]);
    }

    #[test]
    fn apply_bitstream_restriction_sets_zero_reorder_delay() {
        let original = [
            0x67, 0x42, 0xc0, 0x16, 0x95, 0xa0, 0x28, 0x0b, 0xfe, 0x58, 0x40, 0x00, 0x00, 0x03,
            0x00, 0x40, 0x00, 0x00, 0x0a, 0x21,
        ];
        let expected = [
            0x67, 0x42, 0xc0, 0x16, 0x95, 0xa0, 0x28, 0x0b, 0xfe, 0x58, 0x40, 0x00, 0x00, 0x03,
            0x00, 0x40, 0x00, 0x00, 0x0a, 0x23, 0xfa, 0x80,
        ];
        let restricted =
            super::apply_bitstream_restriction(&original).expect("SPS を書き換えられること");
        assert_eq!(restricted, expected);
        // すでに restriction がある SPS はそのまま返す
        let again = super::apply_bitstream_restriction(&restricted).expect("SPS を解析できること");
        assert_eq!(again, restricted);
    }
}
