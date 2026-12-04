fn main() {
    rerun_on_company_settings();
    tauri_build::build();
}

/// `company::Defaults::from_build` reads these when this crate is compiled.
fn rerun_on_company_settings() {
    for name in ["ANT_COMPANY_GATEWAY", "ANT_COMPANY_ISSUER", "ANT_COMPANY_CLIENT_ID", "ANT_COMPANY_MODEL", "ANT_COMPANY_CONTEXT"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
}
