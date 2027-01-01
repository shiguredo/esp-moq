#!/usr/bin/env bash
#
# M5Stack CoreP4X 向けの corep4x-moq アプリをビルドする。
#
# 引数なしの場合はビルドと成果物の確認だけを行う。--flash を指定すると、
# ビルド後に espflash で書き込み、シリアルモニターを開く。
#
# esp-idf-sys は bindgen 用ヘッダーや extra_components の変更をネイティブ
# ビルドへ自動で反映しないことがある。新しい Artifact より bindings/ または
# Cargo.toml の方が新しければ esp-idf-sys を一度クリーンにしてからビルドする。

set -eu

readonly TARGET="riscv32imafc-esp-espidf"
readonly APP_NAME="corep4x-moq"
# bindgen 用ヘッダーと CoreP4X のローカル C コンポーネントの置き場所
readonly COMPONENT_DIRS=(
    "examples/corep4x-moq/bindings"
    "examples/corep4x-moq/components"
    "esp-codec-dev"
    "esp-driver-ppa"
    "esp-h264"
    "esp-opus"
    "esp-usb-cam"
    "esp-cache"
    "esp-moq"
)

PYTHON_SHIM_DIR=""

usage() {
    cat <<'USAGE'
Usage: examples/corep4x-moq/scripts/build-corep4x-moq.sh [--flash]

  (no option)  Build the corep4x-moq ESP-IDF application and verify the artifact.
  --flash      Build, flash it to the connected CoreP4X, and open the monitor.
USAGE
}

cleanup() {
    if [ -n "${PYTHON_SHIM_DIR}" ] && [ -d "${PYTHON_SHIM_DIR}" ]; then
        rm -rf "${PYTHON_SHIM_DIR}"
    fi
}

# ESP-IDF 6.1 のツールは Python 3.10 以降を要求する。macOS の /usr/bin/python3 は
# 3.9 のことがあるので、python3.1x があれば一時ディレクトリに python3 のリンクを
# 作って PATH の先頭へ追加する。python3 も python も見るのは、ESP-IDF の
# スクリプトが両方の名前を使うため。
configure_python() {
    if python3 -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 10) else 1)' >/dev/null 2>&1; then
        return 0
    fi

    for candidate in python3.13 python3.12 python3.11 python3.10; do
        if ! command -v "${candidate}" >/dev/null 2>&1; then
            continue
        fi
        if ! "${candidate}" -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 10) else 1)' >/dev/null 2>&1; then
            continue
        fi

        PYTHON_SHIM_DIR="$(mktemp -d)"
        ln -sf "$(command -v "${candidate}")" "${PYTHON_SHIM_DIR}/python3"
        ln -sf "$(command -v "${candidate}")" "${PYTHON_SHIM_DIR}/python"
        PATH="${PYTHON_SHIM_DIR}:${PATH}"
        export PATH
        echo "    Using ${candidate} as python3"
        return 0
    done

    echo "ERROR: Python 3.10 or later is required to build ESP-IDF." >&2
    exit 1
}

main() {
    mode="build"
    case "${1:-}" in
        "")
            ;;
        --flash)
            mode="flash"
            ;;
        -h | --help)
            usage
            return 0
            ;;
        *)
            echo "ERROR: Unknown argument: $1" >&2
            usage >&2
            exit 1
            ;;
    esac

    script_dir="$(cd "$(dirname "$0")" && pwd)"
    app_dir="$(cd "${script_dir}/.." && pwd)"
    repo_root="$(cd "${app_dir}/../.." && pwd)"
    cd "${repo_root}"

    trap cleanup EXIT

    # シェルを新しく開いた環境でも cargo と rustup を見つけられるようにする。
    if [ -f "$HOME/.cargo/env" ]; then
        # shellcheck disable=SC1090
        . "$HOME/.cargo/env"
    fi

    for tool in cargo rustup ldproxy espflash cmake ninja; do
        if ! command -v "${tool}" >/dev/null 2>&1; then
            echo "ERROR: ${tool} was not found in PATH." >&2
            echo "       Run examples/corep4x-moq/scripts/setup-corep4x-moq.sh first." >&2
            exit 1
        fi
    done

    configure_python

    # examples/corep4x-moq は独立したワークスペースなので、そのマニフェストと target を使う
    manifest="${app_dir}/Cargo.toml"
    artifact="${app_dir}/target/${TARGET}/release/${APP_NAME}"
    if [ -f "${artifact}" ] && { [ -n "$(find "${COMPONENT_DIRS[@]/#/${repo_root}/}" -type f -newer "${artifact}" -print -quit)" ] || [ "${manifest}" -nt "${artifact}" ]; }; then
        echo "==> bindings header or Cargo.toml changed; cleaning esp-idf-sys"
        # esp-idf-sys はビルド依存なので cargo clean -p ではネイティブビルドの
        # 成果物が残ることがある。ビルドスクリプトとネイティブビルドの
        # 出力ディレクトリを直接消して、bindgen と C コンポーネントを確実に作り直す。
        rm -rf "${app_dir}/target/release/build/esp-idf-sys" \
            "${app_dir}/target/${TARGET}/release/build/esp-idf-sys"
    fi

    echo "==> Building the corep4x-moq ESP-IDF application (${TARGET})"
    cargo build --manifest-path "${manifest}" --release --locked --bin corep4x-moq

    if [ ! -f "${artifact}" ]; then
        echo "ERROR: The build artifact was not found: ${artifact}" >&2
        exit 1
    fi
    echo "    Artifact: ${artifact}"
    echo "    Size: $(wc -c < "${artifact}" | tr -d ' ') bytes"

    if [ "${mode}" = "flash" ]; then
        echo "==> Flashing the CoreP4X and opening the serial monitor (Ctrl-C to exit)"
        # アプリのイメージが espflash の既定の 4 MB パーティションに収まらないため、
        # 16 MB フラッシュ向けのパーティションテーブルとプロジェクトの bootloader を
        # 明示して書き込む。
        espflash flash --monitor \
            --bootloader "$(dirname "${artifact}")/bootloader.bin" \
            --partition-table "${app_dir}/partitions.csv" \
            "${artifact}"
    fi
}

main "$@"
