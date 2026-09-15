fn main() {
    if let Err(error) = termstead_terminal_app::run() {
        eprintln!("termstead: {error}");
        std::process::exit(1);
    }
}
