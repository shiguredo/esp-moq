//! Unix epoch 時刻と Group ID の払い出し

use std::time::{SystemTime, UNIX_EPOCH};

use shiguredo_moqt::msf::group::{next_group_id, next_initial_group_id};

/// 現在時刻を Unix epoch からのミリ秒で返す
pub(super) fn unix_ms() -> Result<u64, String> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("system clock is before the Unix epoch: {error}"))?;
    u64::try_from(elapsed.as_millis())
        .map_err(|_| "system clock is outside the u64 millisecond range".to_owned())
}

/// 現在時刻を Unix epoch からのマイクロ秒で返す
pub fn unix_us() -> Result<u64, String> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("system clock is before the Unix epoch: {error}"))?;
    u64::try_from(elapsed.as_micros())
        .map_err(|_| "system clock is outside the u64 microsecond range".to_owned())
}

/// 現在時刻から次に使う Group ID を払い出す
pub(super) fn next_group_id_at(candidate_ms: u64, last: &mut u64) -> Result<u64, String> {
    if *last == 0 {
        // 配信開始の最初の Group だけ時刻を起点にする
        return next_initial_group_id(candidate_ms, last)
            .ok_or_else(|| "MOQT Group ID space is exhausted".to_owned());
    }
    // 同じセッション内の次の Group は +1 にする (draft-ietf-moq-msf-02 §6.1)
    let next = next_group_id(*last).ok_or_else(|| "MOQT Group ID space is exhausted".to_owned())?;
    *last = next;
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 最初の Group ID は渡した時刻から始まること
    #[test]
    fn first_group_id_uses_candidate_time() {
        let mut last = 0;
        assert_eq!(
            next_group_id_at(1_234, &mut last).expect("Group ID を払い出せること"),
            1_234
        );
        assert_eq!(last, 1_234);
    }

    /// 2 回目以降の Group ID は時刻に関係なく +1 されること
    #[test]
    fn later_group_ids_increment_monotonically() {
        let mut last = 1_000;
        assert_eq!(
            next_group_id_at(1_000, &mut last).expect("Group ID を払い出せること"),
            1_001
        );
        assert_eq!(
            next_group_id_at(50, &mut last).expect("Group ID を払い出せること"),
            1_002
        );
    }

    /// Group ID の空間を使い切った場合はエラーになること
    #[test]
    fn exhausted_group_id_space_is_an_error() {
        let mut last = u64::MAX - 1;
        assert_eq!(
            next_group_id_at(0, &mut last).expect("最後の Group ID を払い出せること"),
            u64::MAX
        );
        let error = next_group_id_at(0, &mut last).expect_err("使い切ったらエラーになること");
        assert!(error.contains("exhausted"), "エラー内容: {error}");
    }
}
