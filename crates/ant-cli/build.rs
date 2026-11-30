// `ant_core::company_defaults!` reads these when this crate is compiled.
fn main() {
    for name in ["ANT_COMPANY_GATEWAY", "ANT_COMPANY_ISSUER", "ANT_COMPANY_CLIENT_ID", "ANT_COMPANY_MODEL", "ANT_COMPANY_CONTEXT"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
}
