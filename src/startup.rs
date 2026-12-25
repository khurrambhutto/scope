pub fn require_desktop_user() {
    if let Err(message) = check_user(rustix::process::geteuid().as_raw()) {
        eprintln!("{message}");
        std::process::exit(1);
    }
}

fn check_user(euid: u32) -> Result<(), &'static str> {
    if euid == 0 {
        return Err("Scope cannot run as root. Start it as your regular user.");
    }
    Ok(())
}

#[test]
fn refuses_only_effective_root() {
    assert!(check_user(0).is_err());
    assert!(check_user(1000).is_ok());
}
