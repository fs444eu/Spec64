//! setup.exe of the SpecScope installer folder (see lib.rs).

#![windows_subsystem = "windows"]

static APP: setup::App = setup::App {
    name: "SpecScope",
    description: "System information and diagnostics",
    openrgb: false,
    lang: &[
        ("en", include_str!("../../lang/specscope/en.json")),
        ("ru", include_str!("../../lang/specscope/ru.json")),
        ("uk", include_str!("../../lang/specscope/uk.json")),
        ("es", include_str!("../../lang/specscope/es.json")),
        ("zh", include_str!("../../lang/specscope/zh.json")),
    ],
    manifest: setup::SPECSCOPE_MANIFEST,
    logo: include_bytes!("../../../../assets/logos/specscope.svg"),
};

fn main() {
    std::process::exit(setup::run(&APP));
}
