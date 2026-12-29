use std::process::ExitCode;

fn main() -> ExitCode {
    runtime_keeper::program::run(std::env::args_os().skip(1))
}
