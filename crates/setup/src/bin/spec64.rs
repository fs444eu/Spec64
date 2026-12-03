//! setup.exe of the Spec64 installer folder (see lib.rs).

#![windows_subsystem = "windows"]

static APP: setup::App = setup::App {
    name: "Spec64",
    description: "System information and diagnostics",
    openrgb: false,
    lang: &[
        ("en", include_str!("../../lang/spec64/en.json")),
        ("ru", include_str!("../../lang/spec64/ru.json")),
        ("uk", include_str!("../../lang/spec64/uk.json")),
        ("es", include_str!("../../lang/spec64/es.json")),
        ("zh", include_str!("../../lang/spec64/zh.json")),
    ],
    manifest: setup::SPEC64_MANIFEST,
    logo: include_bytes!("../../../../assets/logos/spec64.svg"),
};

fn main() {
    std::process::exit(setup::run(&APP));
}
