fn main() {
    // The cdylib NAPI registrar is only needed for the transitional
    // `napi-compat` build; the typed rlib API has no NAPI surface.
    if std::env::var_os("CARGO_FEATURE_NAPI_COMPAT").is_some() {
        napi_build::setup();
    }
}
