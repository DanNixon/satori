#[ctor::ctor(unsafe)]
fn init() {
    tracing_subscriber::fmt()
        .with_test_writer()
        .with_max_level(tracing::Level::DEBUG)
        .init();
}

mod one;
mod poc;
mod two;
mod two_local;
