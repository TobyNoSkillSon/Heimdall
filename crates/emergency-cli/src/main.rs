fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // ---- t3native ---- after a switchover Heimdall T3's CLI keeps the installed Heimdall's names (`takeover`).
    let data = args.iter().position(|a| a == "--data-dir").and_then(|i| args.get(i + 1)).map(std::path::PathBuf::from).unwrap_or_else(heimdall_emergency::default_data);
    heimdall_emergency::takeover::adopt(&data);
    let (code, out) = heimdall_emergency::run(&args, None);
    // The approval hook answers nothing for a session Heimdall did not start: no output at all, not a blank line.
    if out.is_empty() {} else if code == 0 { println!("{out}") } else { eprintln!("{out}") }
    std::process::exit(code);
}
