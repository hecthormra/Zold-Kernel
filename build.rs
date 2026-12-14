fn main() {
    // Allow `--cfg embedded_initramfs` (debug/test fallback) without warnings.
    println!("cargo::rustc-check-cfg=cfg(embedded_initramfs)");
    // Rebuild when the embedded image toggles (only relevant when cfg is set).
    println!("cargo::rerun-if-env-changed=ZOLD_EMBED_INITRAMFS");
}
