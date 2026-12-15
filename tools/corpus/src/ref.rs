use clap::Parser;
use jld_corpus::scan::Scan;

#[derive(Parser)]
enum Command {
    Scan(Scan),
}
fn main() -> anyhow::Result<()> {
    let Command::Scan(scan) = Command::parse();
    scan.run()
}
