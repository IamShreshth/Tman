use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Pin {
    pub command: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredPin { Legacy(String), Detailed(Pin) }

pub fn path() -> PathBuf {
    crate::config::path().with_file_name("pinned-commands.json")
}

pub fn load(path: &Path) -> io::Result<Vec<Pin>> {
    match fs::read(path) {
        Ok(data) => serde_json::from_slice::<Vec<StoredPin>>(&data)
            .map(|pins| pins.into_iter().map(|pin| match pin {
                StoredPin::Legacy(command) => Pin { command, description: String::new() },
                StoredPin::Detailed(pin) => pin,
            }).collect())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

pub fn toggle(path: &Path, command: &str) -> io::Result<(Vec<Pin>, bool)> {
    let mut commands = load(path)?;
    let added = if let Some(index) = commands.iter().position(|c| c.command == command) {
        commands.remove(index);
        false
    } else {
        commands.push(Pin { command: command.to_string(), description: String::new() });
        true
    };
    save(path, &commands)?;
    Ok((commands, added))
}

pub fn describe(path: &Path, command: &str, description: &str) -> io::Result<Vec<Pin>> {
    let mut commands = load(path)?;
    let pin = commands.iter_mut().find(|pin| pin.command == command)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "command is no longer pinned"))?;
    pin.description = description.trim().to_string();
    save(path, &commands)?;
    Ok(commands)
}

fn save(path: &Path, commands: &[Pin]) -> io::Result<()> {
    let data = serde_json::to_vec_pretty(commands)?;
    let parent = path.parent().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid pins path"))?;
    fs::create_dir_all(parent)?;
    let mut temporary = None;
    for attempt in 0..100 {
        let tmp = parent.join(format!(".pinned-commands-{}-{attempt}.tmp", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp) {
            Ok(file) => { temporary = Some((tmp, file)); break; }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    let (tmp, mut file) = temporary.ok_or_else(|| io::Error::new(io::ErrorKind::AlreadyExists, "cannot create temporary pins file"))?;
    let result = file.write_all(&data).and_then(|()| fs::rename(&tmp, path));
    if result.is_err() { let _ = fs::remove_file(tmp); }
    result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_round_trip_and_reject_invalid_files() {
        let dir = std::env::temp_dir().join(format!("tman-pins-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("pins.json");
        let cmd = "du -h --max-depth=1 | sort -h";
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, serde_json::to_vec(&[cmd]).unwrap()).unwrap();
        assert_eq!(load(&path).unwrap()[0].description, "");
        describe(&path, cmd, "Folder sizes").unwrap();
        assert_eq!(load(&path).unwrap()[0].description, "Folder sizes");
        assert_eq!(toggle(&path, cmd).unwrap(), (vec![], false));
        assert_eq!(toggle(&path, cmd).unwrap().0[0].command, cmd);
        fs::write(&path, b"invalid").unwrap();
        assert!(toggle(&path, cmd).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"invalid");
        fs::remove_dir_all(dir).unwrap();
    }
}
