//! Searches apps and activates the top hit.
//!
//! ```sh
//! cargo run -p lince-source-apps --example run -- "bloc"            # launch
//! cargo run -p lince-source-apps --example run -- "bloc" --reveal   # show in Explorer
//! cargo run -p lince-source-apps --example run -- "code" --copy     # copy path/AUMID
//! ```

use lince_core::{Activation, Cancel, Query, Source};
use lince_source_apps::{AppSource, launch};

pub fn main() {
    let mut how = Activation::Open;
    let mut words = Vec::new();
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--reveal" => how = Activation::RevealInFolder,
            "--copy" => how = Activation::CopyPath,
            _ => words.push(arg),
        }
    }
    let query = Query::new(&words.join(" "));
    if query.is_empty() {
        eprintln!("usage: run <query> [--reveal | --copy]");
        std::process::exit(2);
    }

    let apps = AppSource::load();
    let mut hits = Vec::new();
    apps.search(&query, 5, &Cancel::never(), &mut hits);
    hits.sort_by_key(|h| std::cmp::Reverse(h.score));
    for h in &hits {
        println!("{:>5}  {}  ({:?})", h.score, h.title, h.action);
    }
    let Some(top) = hits.first() else {
        eprintln!("no app matches {:?}", query.raw);
        std::process::exit(1);
    };

    println!(
        "{how:?}: {} -> {:?} (elevated: {})",
        top.title,
        top.action,
        launch::is_elevated()
    );
    if let Err(e) = launch::execute(&top.action, how) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
    println!("done");
}
