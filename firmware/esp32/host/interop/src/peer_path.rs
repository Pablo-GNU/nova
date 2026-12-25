use std::path::PathBuf;

pub fn program(name: &str) -> PathBuf {
    std::env::var_os("NOVA_TEST_PEER_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("./build"))
        .join(name)
}
