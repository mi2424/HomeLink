//! Development helper: creates two data folders that are already paired with
//! each other, so two instances on one PC can be tested without typing a code.
//!
//!     cargo run -p homelink-core --example dev_pair -- <folder-a> <folder-b>

use std::path::PathBuf;

use homelink_core::store::Store;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let (Some(a), Some(b)) = (args.next(), args.next()) else {
        anyhow::bail!("usage: dev_pair <folder-a> <folder-b>");
    };
    let mut a = Store::load_or_create(&PathBuf::from(a))?;
    let mut b = Store::load_or_create(&PathBuf::from(b))?;
    a.config.name = "PC-A".into();
    b.config.name = "PC-B".into();
    let (key_a, key_b) = (a.public_key()?, b.public_key()?);
    a.upsert_trusted(&key_b, "PC-B", None);
    b.upsert_trusted(&key_a, "PC-A", None);
    a.save()?;
    b.save()?;
    println!("{} {}", a.config.trusted[0].id, b.config.trusted[0].id);
    Ok(())
}
