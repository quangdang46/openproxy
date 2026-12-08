fn main() {
    // napi-rs needs its linker setup only when the compat bridge is built.
    // Cargo exposes enabled features to build scripts as CARGO_FEATURE_<NAME>.
    if std::env::var_os("CARGO_FEATURE_NAPI_COMPAT").is_some() {
        napi_build::setup();
    }
}
