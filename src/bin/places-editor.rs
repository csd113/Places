//! Separate native authoring application; no game frame-loop dependency.

fn main() -> std::process::ExitCode {
    let mut args = std::env::args_os().skip(1).peekable();
    if args.next_if(|argument| argument == "compile").is_some() {
        return places::map_compiler::run_cli(args);
    }
    places::editor::run(args)
}
