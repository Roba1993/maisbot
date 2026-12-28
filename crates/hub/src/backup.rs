//! Writes everything that the hub must not lose as a tar archive, also while the hub is running.
use std::{
    fs,
    io::{IsTerminal, stdout},
    path::Path,
    process::Command,
};

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;

fn run(command: &mut Command) -> Result<()> {
    let status = command.status().context("could not start a program for the backup")?;
    ensure!(status.success(), "a program for the backup failed: {status}");
    Ok(())
}

/// Removes the copy, also after an error.
struct Copy<'a>(&'a Path);

impl Drop for Copy<'_> {
    fn drop(&mut self) {
        fs::remove_dir_all(self.0).ok();
    }
}

pub fn write(data: &Path) -> Result<()> {
    ensure!(!stdout().is_terminal(), "write the backup into a file, for example: robos-hub backup > robos.tar");
    let folder = data.join(format!("backup-{}", std::process::id()));
    fs::create_dir(&folder)?;
    let copy = Copy(&folder);
    // The database first: every file that it names is then still in the repositories.
    let connection = Connection::open(data.join("robos.db"))?;
    connection.execute("VACUUM INTO ?1", [folder.join("robos.db").to_str().context("the data folder has a strange name")?])?;
    fs::copy(data.join("device-code"), folder.join("device-code"))?;
    fs::create_dir(folder.join("files"))?;
    for entry in fs::read_dir(data.join("files"))? {
        let entry = entry?;
        // Git itself reads a consistent state, whatever happens to the repository meanwhile.
        run(Command::new("git")
            .envs([("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_CONFIG_GLOBAL", "/dev/null")])
            .args(["-c", "core.hooksPath=/dev/null", "clone", "-q", "--mirror", "--no-local"])
            .arg(entry.path())
            .arg(folder.join("files").join(entry.file_name())))?;
    }
    run(Command::new("tar").arg("-C").arg(copy.0).args(["-cf", "-", "robos.db", "device-code", "files"]))
}
