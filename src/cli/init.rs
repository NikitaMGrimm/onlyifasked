use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, ensure};

pub(super) fn init(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).context("choose a writable community directory")?;
    ensure!(
        fs::read_dir(dir)?.next().is_none(),
        "choose an empty directory, init will not overwrite existing files"
    );
    fs::create_dir(dir.join("knowledge"))?;
    fs::create_dir(dir.join("sources"))?;
    fs::create_dir(dir.join("data"))?;
    fs::create_dir_all(dir.join("notes/done"))?;
    fs::create_dir(dir.join("suggestions"))?;
    for (name, contents) in [
        (
            "onlyifasked.toml",
            include_str!("templates/onlyifasked.toml"),
        ),
        ("instructions.md", include_str!("templates/instructions.md")),
        ("improve.md", include_str!("templates/improve.md")),
        ("knowledge/faq.md", include_str!("templates/faq.md")),
        (
            "knowledge/about-this-bot.md",
            include_str!("templates/about-this-bot.md"),
        ),
        (
            "data/.gitignore",
            "*.db\n*.db-*\n*.sqlite\n*.sqlite-*\n*.lock\n",
        ),
    ] {
        File::create_new(dir.join(name))?.write_all(contents.as_bytes())?;
    }
    println!("Created a dry-run community.");
    println!("Edit onlyifasked.toml and instructions.md, then replace the sample knowledge.");
    println!("Database: data/onlyifasked.db");
    Ok(())
}
