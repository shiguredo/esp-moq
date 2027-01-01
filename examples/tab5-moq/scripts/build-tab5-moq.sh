#!/usr/bin/env bash
#
# M5Stack Tab5 (ESP32-P4) 向けの tab5-moq アプリをビルドする。
#
# 引数なしの場合はビルドと成果物の確認だけを行う。--flash を指定すると、
# ビルド後に espflash で書き込み、シリアルモニターを開く。
#
# esp-idf-sys は bindgen 用ヘッダーや extra_components の変更をネイティブ
# ビルドへ自動で反映しないことがある。新しい Artifact より bindings/ または
# Cargo.toml の方が新しければ esp-idf-sys を一度クリーンにしてからビルドする。

set -eu

readonly TARGET="riscv32imafc-esp-espidf"
readonly APP_NAME="tab5-moq"
# bindgen 用ヘッダー (examples/tab5-moq/bindings とルートの bindings クレート) の置き場所
readonly COMPONENT_DIRS=(
    "examples/tab5-moq/bindings"
    "esp-codec-dev"
    "esp-h264"
    "esp-video"
    "esp-opus"
    "esp-cache"
    "esp-driver-ppa"
    "esp-moq"
)

PYTHON_SHIM_DIR=""

usage() {
    cat <<'USAGE'
Usage: examples/tab5-moq/scripts/build-tab5-moq.sh [--flash]

  (no option)  Build the tab5-moq ESP-IDF application and verify the artifact.
  --flash      Build, flash it to the connected Tab5, and open the monitor.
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
            echo "       Run examples/tab5-moq/scripts/setup-tab5-moq.sh first." >&2
            exit 1
        fi
    done

    configure_python

    # examples/tab5-moq は独立したワークスペースなので、そのマニフェストと target を使う
    manifest="${app_dir}/Cargo.toml"
    artifact="${app_dir}/target/${TARGET}/release/${APP_NAME}"
    if [ -f "${artifact}" ] && { [ -n "$(find "${COMPONENT_DIRS[@]/#/${repo_root}/}" -type f -newer "${artifact}" -print -quit)" ] || [ "${manifest}" -nt "${artifact}" ]; }; then
        echo "==> bindings header or Cargo.toml changed; cleaning esp-idf-sys"
        cargo clean --manifest-path "${manifest}" -p esp-idf-sys
    fi

    echo "==> Building the tab5-moq ESP-IDF application (${TARGET})"
    cargo build --manifest-path "${manifest}" --release --locked --bin tab5-moq

    if [ ! -f "${artifact}" ]; then
        echo "ERROR: The build artifact was not found: ${artifact}" >&2
        exit 1
    fi
    echo "    Artifact: ${artifact}"
    echo "    Size: $(wc -c < "${artifact}" | tr -d ' ') bytes"

    if [ "${mode}" = "flash" ]; then
        echo "==> Flashing the Tab5 and opening the serial monitor (Ctrl-C to exit)"
        cargo run --manifest-path "${manifest}" --release --locked --bin tab5-moq
    fi
}

main "$@"
