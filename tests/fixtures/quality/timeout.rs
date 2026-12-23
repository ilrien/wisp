#[test]
fn deliberate_timeout() {
    loop {
        std::thread::park();
    }
}
