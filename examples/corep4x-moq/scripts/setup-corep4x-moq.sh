#!/usr/bin/env bash
#
# M5Stack CoreP4X 向けの ESP-IDF 開発環境をセットアップする。
#
# ESP-IDF 本体とそのツールチェーンは esp-idf-sys が初回のビルドで
# ~/.espressif へ取得する。ここでは Rust のツールチェーン、ESP-IDF のビルドに
# 必要なホストツール、書き込みに使う cargo ツールを用意する。
#
# 何度実行しても同じ状態になるようにしている。

set -eu

# ルートの rust-toolchain.toml と同じ値。ESP-IDF 向け std を build-std で
# ビルドできる nightly に固定している (rust-lang/rust#164555)。
readonly NIGHTLY_TOOLCHAIN="nightly-2026-10-19"

usage() {
    cat <<'USAGE'
Usage: examples/corep4x-moq/scripts/setup-corep4x-moq.sh

  Install the Rust toolchains and host tools used to build the CoreP4X app.
USAGE
}

require_command() {
    if ! command -v "$1" >/dev/null 2>&1; then
        echo "ERROR: $1 was not found in PATH." >&2
        exit 1
    fi
}

# Python 3.10 以降なら成功する。ESP-IDF 6.1 は 3.10 以降を要求する。
python_is_supported() {
    "$1" -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 10) else 1)' >/dev/null 2>&1
}

# Python 3.10 以降の実行ファイルを探して名前を返す。
find_supported_python() {
    for candidate in python3 python3.13 python3.12 python3.11 python3.10; do
        if command -v "${candidate}" >/dev/null 2>&1 && python_is_supported "${candidate}"; then
            echo "${candidate}"
            return 0
        fi
    done
    return 1
}

main() {
    case "${1:-}" in
        "")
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

    require_command rustup
    require_command cargo

    script_dir="$(cd "$(dirname "$0")" && pwd)"
    app_dir="$(cd "${script_dir}/.." && pwd)"
    repo_root="$(cd "${app_dir}/../.." && pwd)"
    cd "${repo_root}"

    # corep4x-moq は ESP-IDF 向けの std を build-std でビルドするため nightly を使う。
    # esp-idf-sys が bindings を整形するのに rustfmt を使うので、これも入れる。
    echo "==> Installing the ESP-IDF Rust toolchain (${NIGHTLY_TOOLCHAIN})"
    if rustup toolchain list | grep -q "^${NIGHTLY_TOOLCHAIN}"; then
        rustup component add rust-src rustfmt --toolchain "${NIGHTLY_TOOLCHAIN}"
    else
        rustup toolchain install "${NIGHTLY_TOOLCHAIN}" --profile minimal \
            --component rust-src --component rustfmt
    fi

    # esp-idf-sys が生成したリンカー設定を rustc から GCC へ渡すツールと、
    # CoreP4X への書き込み・モニターに使うツール。
    echo "==> Installing ldproxy and espflash"
    for tool in ldproxy espflash; do
        if ! command -v "${tool}" >/dev/null 2>&1; then
            cargo install "${tool}" --locked
        fi
    done

    # ESP-IDF のビルドに必要なホストツール。macOS で Homebrew があれば自動で入れる。
    # ccache はビルドを速くするだけで、無くてもビルドできる。
    missing=""
    for tool in cmake ninja git; do
        if ! command -v "${tool}" >/dev/null 2>&1; then
            missing="${missing} ${tool}"
        fi
    done
    if ! find_supported_python >/dev/null; then
        missing="${missing} python3(>=3.10)"
    fi
    if ! command -v ccache >/dev/null 2>&1; then
        echo "NOTE: ccache was not found. The build works without it, but ccache speeds it up."
    fi

    if [ -n "${missing}" ]; then
        echo "==> Missing host tools:${missing}"
        if [ "$(uname -s)" = "Darwin" ] && command -v brew >/dev/null 2>&1; then
            echo "==> Installing host tools with Homebrew"
            # Homebrew の python@3.12 は python3 としてリンクされない。
            # examples/corep4x-moq/scripts/build-corep4x-moq.sh が python3.12 を見つけて一時的に python3 として使う。
            brew install cmake ninja ccache python@3.12
        else
            echo "ERROR: Install the missing host tools and run this script again." >&2
            echo "       Debian/Ubuntu example:" >&2
            echo "         sudo apt-get install cmake ninja-build ccache python3 python3-venv git" >&2
            exit 1
        fi
    fi

    # Homebrew で入れた python3.12 を python3 として使える環境なら表示する。
    if find_supported_python >/dev/null; then
        echo "    Python: $(find_supported_python) ($("$(find_supported_python)" --version 2>&1))"
    fi
    echo "    cmake: $(cmake --version | head -n 1)"
    echo "    ninja: $(ninja --version)"
    echo "    espflash: $(espflash --version)"
    echo "    ldproxy: installed"

    echo "==> Setup is complete"
    echo "    Next: examples/corep4x-moq/scripts/build-corep4x-moq.sh"
    echo "    The first build downloads ESP-IDF v6.1.1 and its tools into ~/.espressif."
}

main "$@"
