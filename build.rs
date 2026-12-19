fn main() {
    #[cfg(windows)]
    {
        let mut res = winres::WindowsResource::new();
        res.set_icon("assets/rwmanager.ico");
        res.compile().ok();
    }
    println!("cargo:rerun-if-changed=assets/rwmanager.ico");
}
