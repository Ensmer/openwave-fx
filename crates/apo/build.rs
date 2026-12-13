fn main() {
    // COM wants DllGetClassObject and DllCanUnloadNow exported without an
    // import-library entry (PRIVATE); rustc's export list can't say so, and
    // the linker warns (LNK4104). The exports are right as they are.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-cdylib-link-arg=/IGNORE:4104");
    }
}
