//! Development tasks (`cargo xtask <task>`) — skeleton; tasks added in later milestones.

fn main() {
    let task = std::env::args().nth(1);
    match task.as_deref() {
        None => eprintln!("usage: cargo xtask <task>\n\nno tasks available yet"),
        Some(t) => {
            eprintln!("unknown task: {t}");
            std::process::exit(2);
        }
    }
}
