#[ctor::ctor(unsafe)]
fn init() {
    tracing_subscriber::fmt()
        .with_test_writer()
        .with_max_level(tracing::Level::DEBUG)
        .init();
}

mod archive;
mod common;
mod expiry;
