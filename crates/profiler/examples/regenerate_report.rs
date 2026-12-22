//! Regenerate the Markdown (and optionally HTML) presentation of a finished
//! profile from its raw `profile.json`, without taking a new capture. The
//! JSON input is only read, never modified.
//!
//! ```text
//! cargo run --locked -p beichen-profiler --example regenerate_report -- \
//!   <profile.json> <report.md> [profile.html]
//! ```

use std::io::Write;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 || args.len() > 3 {
        eprintln!(
            "usage: regenerate_report <profile.json> <report.md> [profile.html]"
        );
        return ExitCode::from(2);
    }
    let text = match std::fs::read_to_string(&args[0]) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("read {}: {e}", args[0]);
            return ExitCode::FAILURE;
        }
    };
    let input = match beichen_profiler::report_input_from_json(&text) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("parse {}: {e}", args[0]);
            return ExitCode::FAILURE;
        }
    };
    let mut md = Vec::new();
    if let Err(e) = beichen_profiler::write_markdown(&input, &mut md) {
        eprintln!("render markdown: {e}");
        return ExitCode::FAILURE;
    }
    if let Err(e) = std::fs::write(&args[1], &md) {
        eprintln!("write {}: {e}", args[1]);
        return ExitCode::FAILURE;
    }
    println!("wrote {} ({} lines)", args[1], md.iter().filter(|&&b| b == b'\n').count());
    if let Some(html_path) = args.get(2) {
        let mut html: Vec<u8> = Vec::new();
        if let Err(e) = beichen_profiler::write_html(&input, &mut html) {
            eprintln!("render html: {e}");
            return ExitCode::FAILURE;
        }
        if let Err(e) = std::fs::File::create(html_path).and_then(|mut f| f.write_all(&html)) {
            eprintln!("write {html_path}: {e}");
            return ExitCode::FAILURE;
        }
        println!("wrote {html_path} ({} bytes)", html.len());
    }
    ExitCode::SUCCESS
}
