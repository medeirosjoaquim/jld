use clap::Parser;
use jld_corpus::generate::Generate;
fn main() -> anyhow::Result<()> {
    let args = Generate::parse();
    let start = std::time::Instant::now();
    let m = args.run()?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&m)?)
    }
    eprintln!(
        "wrote {} records, {} files, {} bytes in {:.3} s",
        m.records,
        m.files,
        m.bytes,
        start.elapsed().as_secs_f64()
    );
    Ok(())
}
