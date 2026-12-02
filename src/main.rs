fn main() {
    std::process::exit(orcli::app::run(std::env::args_os().skip(1).collect()));
}
