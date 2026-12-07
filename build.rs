fn main() {
    // Las traducciones (i18n/<idioma>/LC_MESSAGES/alarvimail.po) van dentro del
    // binario: sin ficheros sueltos y sin coste mientras no se elige otro idioma.
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent".into())
        .with_bundled_translations("i18n")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("ui/app.slint", config).expect("interfaz Slint");
    println!("cargo:rerun-if-changed=i18n");
}
