fn main() {
    println!("cargo:rerun-if-changed=data/resources");
    glib_build_tools::compile_resources(
        &["data/resources"],
        "data/resources/com.github.marcvernet.Weather.gresource.xml",
        "com.github.marcvernet.Weather.gresource",
    );
}
