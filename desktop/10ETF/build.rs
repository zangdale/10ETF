fn main() {
    #[cfg(target_os = "macos")]
    {
        cc::Build::new()
            .file("src/menu_color.m")
            .flag("-fobjc-arc")
            .compile("menu_color");
        println!("cargo:rustc-link-lib=framework=AppKit");
        println!("cargo:rerun-if-changed=src/menu_color.m");
        println!("cargo:rerun-if-changed=logo.png");
    }
}
