fn main() {
    // Ships the Windows App Runtime next to the program, so nothing has to be
    // installed on the machine that runs it.
    #[cfg(windows)]
    windows_reactor_setup::as_self_contained();
}
