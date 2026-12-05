fn main() {
    // Ships the Windows App Runtime next to the program, so nothing has to be
    // installed on the machine that runs it.
    #[cfg(windows)]
    windows_reactor_setup::as_self_contained();

    // The program icon, drawn from `data/org.ferry.Ferry.svg` (16-256 px).
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=ferry.ico");
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("ferry.ico");
        resource.set("FileDescription", "Ferry");
        resource.set("ProductName", "Ferry");
        resource.compile().expect("cannot embed the program icon");
    }
}
