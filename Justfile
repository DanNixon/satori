default: check


check: \
    check-nix-fmt \
    check-typos \
    check-mdl \
    check-deny \
    check-rust-fmt \
    check-clippy \
    check-test

check-nix-fmt:
    alejandra -q -c .

check-typos:
    typos

check-mdl:
    mdl -g .

check-deny:
    cargo deny check

check-rust-fmt:
    cargo fmt --all -- --check

check-clippy:
    cargo clippy --all-targets -- -D warnings

check-test:
    cargo test


fmt: \
    fmt-nix \
    fmt-typos \
    fmt-rust

fmt-nix:
    alejandra -q .

fmt-typos:
    typos --write-changes

fmt-rust:
    cargo fmt


build:
    cargo build --all-targets
