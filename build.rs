fn main() {
    #[cfg(windows)]
    {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let rc = manifest.join("assets").join("rsc.rc");
        if rc.exists() {
            embed_resource::compile(&rc, embed_resource::NONE);
        }
    }
}
