// ESP32-P4 の L1 D-cache プリロード戦略を既定の 0 (round-robin) に戻す。
//
// ESP-IDF 6.1 の cache_hal_init() は L1 D-cache の undef_op を 2 (random arbitration)
// に設定する。ESP32-P4 ではこの設定でデュアルコア時にキャッシュの livelock が
// 発生し、有効なアドレスへのロード/ストアが access fault になることがある
// (IDFGH-18624)。L1 D-cache だけを 0 に戻し、L1 I-cache と L2 は既定の 2 のままにする。
#include "hal/cache_ll.h"

// L1 D-cache のプリロード戦略を 0 (round-robin) に戻す。
// この関数は Rust 側から参照してオブジェクトをリンクさせ、下のコンストラクターで
// スケジューラー起動前に実行する。
void esp_cache_arbiter_fix_apply(void)
{
    cache_ll_preload_set_strategy(CACHE_LL_LEVEL_INT_MEM, CACHE_TYPE_DATA, CACHE_LL_ID_ALL,
                                  CACHE_LL_PRELOAD_UNTIL_FETCH_DONE);
}

__attribute__((constructor(101)))
static void fix_l1_dcache_preload_arbitration(void)
{
    esp_cache_arbiter_fix_apply();
}
