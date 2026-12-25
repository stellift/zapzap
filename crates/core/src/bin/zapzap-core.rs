fn main() {
    if std::env::args().nth(1).as_deref() == Some("--demo") {
        return zapzap_core::demo::run();
    }
    eprintln!("usage: zapzap-core --demo   (the real connection is zapzap-engine; see scripts/run-linux.sh)");
    std::process::exit(2);
}
