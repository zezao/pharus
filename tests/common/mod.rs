pub fn require_all() -> bool {
    std::env::var_os("PHARUS_TEST_REQUIRE_ALL")
        .is_some_and(|value| !value.is_empty() && value.to_string_lossy() != "0")
}

pub fn skip_required(message: impl AsRef<str>) {
    let message = message.as_ref();
    if require_all() {
        panic!("required test dependency unavailable: {message}");
    }
    eprintln!("skipping: {message}");
}
