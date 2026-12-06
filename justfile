set windows-shell := ["powershell.exe", "-NoLogo", "-Command"]

default:
    @just --list

fmt:
    cargo fmt --all

build:
    cargo build --workspace --all-targets

build-win:
    cargo build -p klar-rgb --target x86_64-pc-windows-gnu

build-win-release:
    cargo build -p klar-rgb --release --target x86_64-pc-windows-gnu

install:
    cargo install --path crates/klar-rgb

run *args:
    cargo run -p klar-rgb -- {{args}}

run-win *args: build-win
    ./target/x86_64-pc-windows-gnu/debug/klar-rgb.exe {{args}}

run-win-release *args: build-win-release
    ./target/x86_64-pc-windows-gnu/release/klar-rgb.exe {{args}}

test:
    cargo test --workspace --all-targets -- -q

lint:
    cargo clippy --workspace --all-targets -- -D warnings

check:
    cargo fmt --all --check
    just lint
    just test
