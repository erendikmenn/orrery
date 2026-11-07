//! Runs inputs through a target outside AFL++, so a crash prints its panic:
//! `replay <target> <file>...`.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((name, files)) = args.split_first() else {
        eprintln!("usage: replay <target> <file>...");
        std::process::exit(2);
    };
    let Some((_, run)) = orrery_fuzz::targets::ALL
        .iter()
        .find(|(target, _)| target == name)
    else {
        eprintln!("no target {name}");
        std::process::exit(2);
    };
    for file in files {
        let data = std::fs::read(file).expect("a readable input");
        let started = std::time::Instant::now();
        run(&data);
        println!("{file}: ok in {:?}", started.elapsed());
    }
}
