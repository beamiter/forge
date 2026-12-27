#!/usr/bin/env bash
# Development convenience script. All native build commands run inside the
# pinned flake so `make verify` uses the same GTK toolchain as CI.

set -Eeuo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd)"
CMD="${1:-run}"

usage() {
    echo "Usage: $0 {run|build|test|test-display|check|fmt|clippy|security|verify|package|clean|watch}"
    echo
    echo "Commands:"
    echo "  run          - Run forge in development mode"
    echo "  build        - Build the optimized release binary"
    echo "  test         - Run the standard Rust targets"
    echo "  test-display - Run explicit GTK/VTE regressions under Xvfb"
    echo "  check        - Check the standard Rust targets"
    echo "  fmt          - Format the Rust source"
    echo "  clippy       - Run the repository lint policy"
    echo "  security     - Audit dependencies and shell scripts"
    echo "  verify       - Run the complete local quality gate"
    echo "  package      - Build a system-linked relocatable release bundle"
    echo "  clean        - Remove Cargo build artifacts"
    echo "  watch        - Watch the source and rerun forge"
}

case "${CMD}" in
    run|build|test|test-display|check|fmt|clippy|security|verify|package|clean|watch) ;;
    *)
        usage
        exit 1
        ;;
esac

if [[ "${CMD}" != package ]] && ! command -v nix >/dev/null 2>&1; then
    echo "Error: Nix with flakes support is required." >&2
    echo "Install Nix, then retry. CI uses the same flake environment." >&2
    exit 1
fi
if [[ "${CMD}" == package ]] && ! command -v cargo >/dev/null 2>&1; then
    echo "Error: Cargo and the system GTK development libraries are required for portable packaging." >&2
    exit 1
fi
if [[ "${CMD}" == package && -n "${IN_NIX_SHELL:-}" ]]; then
    echo "Error: portable packaging must run outside a Nix development shell." >&2
    echo "Exit the shell and run 'make package' with the system GTK toolchain." >&2
    exit 1
fi

cd "${PROJECT_ROOT}"

run_in_nix() {
    nix develop --command "$@"
}

case "${CMD}" in
    run)
        echo "Running forge in development mode..."
        run_in_nix cargo run --features shared-terminal --locked
        ;;

    build)
        echo "Building forge..."
        run_in_nix cargo build --release --features shared-terminal --locked
        ;;

    test)
        echo "Running tests..."
        run_in_nix cargo test --tests --features shared-terminal --locked --no-fail-fast
        nix develop .#vte-oracle --command python3 tools/vte-oracle/run.py test --lib --features shared-terminal --no-fail-fast
        ;;

    test-display)
        echo "Running display-backed GTK/VTE regressions..."
        nix develop .#vte-oracle --command bash scripts/test-gtk-display.sh
        ;;

    check)
        echo "Checking code..."
        run_in_nix cargo check --all-targets --features shared-terminal --locked
        ;;

    fmt)
        echo "Formatting Rust source..."
        run_in_nix cargo fmt --all
        ;;

    clippy)
        echo "Running Clippy..."
        run_in_nix cargo clippy --all-targets --features shared-terminal --locked -- -D warnings
        ;;

    security)
        echo "Running dependency and shell-script security checks..."
        run_in_nix bash scripts/security-check.sh
        ;;

    verify)
        echo "Running the complete quality gate..."
        # Expansion belongs to the inner Nix shell.
        # shellcheck disable=SC2016
        nix develop .#vte-oracle --command bash -c '
            set -Eeuo pipefail
            bash scripts/privacy-check.sh
            python3 tools/check-process-bundle.py
            python3 scripts/check-shared-core-pin.py
            python3 scripts/test-shared-core-pin.py
            python3 scripts/test-codex-html-preview.py
            cargo fmt --all -- --check
            cargo check --all-targets --features shared-terminal --locked
            cargo test --tests --features shared-terminal --locked --no-fail-fast
            python3 tools/vte-oracle/run.py test --lib --features shared-terminal --no-fail-fast
            GTK_A11Y=none GDK_BACKEND=x11 GSK_RENDERER=cairo dbus-run-session -- xvfb-run -a \
                cargo test --locked --test document_highlights -- --ignored --skip search_benchmark
            bash scripts/test-gtk-display.sh
            cargo clippy --all-targets --features shared-terminal --locked -- -D warnings
            RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --features shared-terminal --locked
            cargo build --release --features shared-terminal --locked
            mapfile -t shell_files < <(find scripts packaging -type f -name "*.sh" -print | sort)
            bash -n "${shell_files[@]}"
            bash scripts/test-install-paths.sh
        '
        ;;

    package)
        echo "Building a system-linked relocatable release bundle..."
        package_target_dir="${PACKAGE_TARGET_DIR:-target/system-package}"
        CARGO_TARGET_DIR="${package_target_dir}" cargo build --release --features shared-terminal --locked
        bash scripts/package-release.sh "${package_target_dir}/release/forge"
        ;;

    clean)
        echo "Cleaning build artifacts..."
        run_in_nix cargo clean
        ;;

    watch)
        echo "Watching source and rerunning forge..."
        run_in_nix cargo watch -x "run --features shared-terminal --locked"
        ;;
esac
