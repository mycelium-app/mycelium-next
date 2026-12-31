use std::{
    collections::BTreeMap,
    fs::{File, Permissions},
    io::{self, Read},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
};

use bzip2::read::MultiBzDecoder;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::{fs, process::Command, task::spawn_blocking};
use zip::ZipArchive;

use crate::{Error, Result, beside, download, remove};

const LIST: &str = "share/mycelium-runtime/tools.json";
const TOOLS: &str = "tools";
/// The ending of the file beside a tool that holds its [`Contents`].
const CONTENTS: &str = "contents.json";

/// What every file and link of a tool was when it was unpacked.
type Contents = BTreeMap<PathBuf, String>;

/// An agent or helper that its makers publish.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
struct Tool {
    name: String,
    version: String,
    downloads: Vec<Download>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
struct Download {
    address: String,
    sha256: String,
    form: Form,
    /// Inside the tool's folder.
    #[serde(default)]
    to: PathBuf,
    /// How many outer folders of a tar are left out.
    #[serde(default)]
    strip: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Form {
    Tar,
    Zip,
    /// One compressed program.
    Bzip2,
    /// One program.
    File,
}

/// Completes the tools of the version in `folder`, also those that lost or
/// changed a file. One that is whole in another version in `versions` is
/// linked, not downloaded.
pub async fn fetch(folder: &Path, versions: &Path) -> Result<()> {
    let tools = list(folder).await?;
    let others = tools_of_versions(versions).await?;
    fs::create_dir_all(folder.join(TOOLS)).await?;
    for tool in tools {
        let finished = folder.join(TOOLS).join(&tool.name);
        if is_whole(&finished).await? {
            continue;
        }

        let unfinished = beside(&finished, "unfinished");
        remove(&unfinished).await?;
        let mut same = None;
        for (other, there) in &others {
            if *other == tool && is_whole(there).await? {
                same = Some(there);
                break;
            }
        }

        let contents = match same {
            Some(there) => {
                link(&tool.name, there, &unfinished).await?;
                fs::read(beside(there, CONTENTS)).await?
            }
            None => {
                eprintln!("Fetching {} {}", tool.name, tool.version);
                fetch_one(&tool, &unfinished).await?;
                let unpacked = unfinished.clone();
                let contents = blocking(&tool.name, move || contents_of(&unpacked)).await?;
                serde_json::to_vec(&contents)?
            }
        };
        remove(&finished).await?;
        fs::write(beside(&finished, CONTENTS), contents).await?;
        fs::rename(unfinished, finished).await?;
    }

    Ok(())
}

async fn list(folder: &Path) -> Result<Vec<Tool>> {
    match fs::read(folder.join(LIST)).await {
        Ok(list) => Ok(serde_json::from_slice(&list)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

/// The tools of every version that is there, and their folders.
async fn tools_of_versions(versions: &Path) -> Result<Vec<(Tool, PathBuf)>> {
    let mut found = Vec::new();
    let mut folders = fs::read_dir(versions).await?;
    while let Some(folder) = folders.next_entry().await? {
        let folder = folder.path();
        for tool in list(&folder).await.unwrap_or_default() {
            let there = folder.join(TOOLS).join(&tool.name);
            if fs::try_exists(&there).await? {
                found.push((tool, there));
            }
        }
    }

    Ok(found)
}

async fn link(name: &str, there: &Path, to: &Path) -> Result<()> {
    let mut copy = Command::new("cp");
    copy.arg("-al").arg(there).arg(to);
    run(name, copy).await
}

async fn fetch_one(tool: &Tool, folder: &Path) -> Result<()> {
    fs::create_dir_all(folder).await?;
    let downloaded = beside(folder, "download");
    for download in &tool.downloads {
        download::file(&download.address, &download.sha256, &downloaded).await?;
        let to = folder.join(&download.to);
        match download.form {
            Form::Tar => {
                fs::create_dir_all(&to).await?;
                unpack_tar(&tool.name, &downloaded, &to, download.strip).await?;
            }
            Form::Zip => unpack_zip(&tool.name, &downloaded, to).await?,
            Form::Bzip2 | Form::File => {
                let is_packed = download.form == Form::Bzip2;
                save_program(&tool.name, &downloaded, to, is_packed).await?;
            }
        }

        fs::remove_file(&downloaded).await?;
    }

    Ok(())
}

pub async fn unpack_tar(name: &str, archive: &Path, to: &Path, strip: u32) -> Result<()> {
    let mut tar = Command::new("tar");
    tar.arg("-xf").arg(archive).arg("-C").arg(to);
    tar.arg("--no-same-owner");
    tar.arg(format!("--strip-components={strip}"));
    run(name, tar).await
}

async fn unpack_zip(name: &str, archive: &Path, to: PathBuf) -> Result<()> {
    let archive = archive.to_owned();
    blocking(name, move || {
        let mut archive = ZipArchive::new(File::open(archive)?)?;
        archive.extract(to)?;
        Ok(())
    })
    .await
}

async fn save_program(name: &str, from: &Path, to: PathBuf, is_packed: bool) -> Result<()> {
    let from = from.to_owned();
    blocking(name, move || {
        if let Some(folder) = to.parent() {
            std::fs::create_dir_all(folder)?;
        }

        let mut from = File::open(from)?;
        let mut program = File::create(to)?;
        if is_packed {
            io::copy(&mut MultiBzDecoder::new(from), &mut program)?;
        } else {
            io::copy(&mut from, &mut program)?;
        }

        program.set_permissions(Permissions::from_mode(0o755))
    })
    .await
}

/// Whether a tool still has everything it was unpacked with. What it added to
/// its folder itself does not matter.
async fn is_whole(tool: &Path) -> Result<bool> {
    let Ok(contents) = fs::read(beside(tool, CONTENTS)).await else {
        return Ok(false);
    };
    let Ok(contents) = serde_json::from_slice::<Contents>(&contents) else {
        return Ok(false);
    };
    let tool = tool.to_owned();
    let is_whole = spawn_blocking(move || {
        tool.is_dir()
            && contents
                .iter()
                .all(|(path, was)| describe(&tool.join(path)).is_ok_and(|is| is == *was))
    });
    Ok(is_whole.await.map_err(io::Error::other)?)
}

fn contents_of(tool: &Path) -> io::Result<Contents> {
    let mut contents = Contents::new();
    let mut folders = vec![tool.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                folders.push(path);
            } else {
                let inside = path.strip_prefix(tool).map_err(io::Error::other)?;
                contents.insert(inside.to_owned(), describe(&path)?);
            }
        }
    }

    Ok(contents)
}

/// The target of a link, or the mode and SHA-256 of a file.
fn describe(path: &Path) -> io::Result<String> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.is_symlink() {
        return Ok(format!("to {}", std::fs::read_link(path)?.display()));
    }

    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut bytes = vec![0; 1 << 16];
    loop {
        let read = file.read(&mut bytes)?;
        if read == 0 {
            break;
        }

        digest.update(&bytes[..read]);
    }

    let mode = metadata.permissions().mode() & 0o777;
    Ok(format!("{mode:o} {}", download::hex(digest)))
}

async fn blocking<T: Send + 'static>(
    name: &str,
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T> {
    let done = spawn_blocking(work).await;
    let done = done.unwrap_or_else(|stopped| Err(io::Error::other(stopped)));
    done.map_err(|error| Error::Unpack {
        name: name.to_owned(),
        reason: error.to_string(),
    })
}

async fn run(name: &str, mut command: Command) -> Result<()> {
    command.stdin(Stdio::null()).kill_on_drop(true);
    let failed = |reason: String| Error::Unpack {
        name: name.to_owned(),
        reason,
    };
    let output = command.output().await;
    let output = output.map_err(|error| failed(error.to_string()))?;
    if !output.status.success() {
        let errors = String::from_utf8_lossy(&output.stderr);
        return Err(failed(errors.trim().to_owned()));
    }

    Ok(())
}
