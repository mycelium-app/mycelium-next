#![allow(clippy::unwrap_used)]

use std::{fs, io::Read, os::unix::fs::symlink, path::Path, process::Command};

use runtime_client::app::folder::{FolderError, Place};
use tempfile::{TempDir, tempdir};

fn folder_with(files: &[(&str, &str)]) -> TempDir {
    let folder = tempdir().unwrap();
    for (path, text) in files {
        let path = folder.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    folder
}

fn read(place: &Place) -> Result<String, FolderError> {
    let (mut file, size) = place.open()?;
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    assert_eq!(size, text.len() as u64);
    Ok(text)
}

fn names(folder: &Path, most: usize) -> Vec<(String, bool)> {
    let found = Place::find(folder, "").unwrap().list(most).unwrap();
    found
        .into_iter()
        .map(|found| (found.name, found.is_folder))
        .collect()
}

#[test]
fn a_file_is_read_also_through_links_that_stay_inside() {
    let folder = folder_with(&[("notes/orion.md", "74%")]);
    symlink("notes", folder.path().join("also")).unwrap();
    symlink("notes/orion.md", folder.path().join("newest")).unwrap();
    for path in ["notes/orion.md", "also/orion.md", "newest"] {
        let place = Place::find(folder.path(), path).unwrap();
        assert_eq!(read(&place).unwrap(), "74%", "{path}");
    }
}

#[test]
fn a_folder_that_is_reached_through_a_link_itself_can_be_used() {
    let folder = folder_with(&[("work/orion.md", "74%")]);
    let link = folder.path().join("current");
    symlink("work", &link).unwrap();
    let place = Place::find(&link, "orion.md").unwrap();
    assert_eq!(read(&place).unwrap(), "74%");
}

#[test]
fn nothing_outside_the_folder_is_found() {
    let outside = folder_with(&[("secret", "value")]);
    let folder = folder_with(&[("inside", "")]);
    symlink(outside.path(), folder.path().join("link")).unwrap();
    symlink(outside.path().join("secret"), folder.path().join("file")).unwrap();
    let absolute = outside.path().join("secret");
    let name = outside.path().file_name().unwrap().to_str().unwrap();
    let above = format!("../{name}/secret");
    let paths = [
        "link",
        "link/secret",
        "file",
        "..",
        "link/../inside",
        above.as_str(),
        absolute.to_str().unwrap(),
    ];
    for path in paths {
        let found = Place::find(folder.path(), path);
        assert!(matches!(found, Err(FolderError::Outside)), "{path}");
    }
}

#[test]
fn a_file_that_became_a_link_is_not_opened() {
    let outside = folder_with(&[("secret", "value")]);
    let folder = folder_with(&[("notes/orion.md", "74%")]);
    let place = Place::find(folder.path(), "notes/orion.md").unwrap();
    let file = folder.path().join("notes/orion.md");
    fs::remove_file(&file).unwrap();
    symlink(outside.path().join("secret"), &file).unwrap();
    assert!(matches!(place.open(), Err(FolderError::Io(_))));
}

#[test]
fn nothing_is_opened_once_a_folder_on_the_way_became_a_link() {
    let outside = folder_with(&[("deep/orion.md", "value")]);
    let folder = folder_with(&[("notes/deep/orion.md", "74%")]);
    let file = Place::find(folder.path(), "notes/deep/orion.md").unwrap();
    let below = Place::find(folder.path(), "notes/deep").unwrap();
    fs::rename(folder.path().join("notes"), folder.path().join("old")).unwrap();
    symlink(outside.path(), folder.path().join("notes")).unwrap();
    assert!(matches!(file.open(), Err(FolderError::Io(_))));
    assert!(matches!(below.list(10), Err(FolderError::Io(_))));
}

#[test]
fn nothing_is_opened_once_the_chats_folder_became_a_link() {
    let outside = folder_with(&[("orion.md", "value")]);
    let around = folder_with(&[("work/orion.md", "74%")]);
    let work = around.path().join("work");
    let file = Place::find(&work, "orion.md").unwrap();
    let whole = Place::find(&work, "").unwrap();
    fs::rename(&work, around.path().join("old")).unwrap();
    symlink(outside.path(), &work).unwrap();
    assert!(matches!(file.open(), Err(FolderError::Io(_))));
    assert!(matches!(whole.list(10), Err(FolderError::Io(_))));
}

#[test]
fn a_pipe_and_a_folder_are_not_files() {
    let folder = folder_with(&[("notes/orion.md", "")]);
    let pipe = folder.path().join("pipe");
    let made = Command::new("mkfifo").arg(&pipe).status().unwrap();
    assert!(made.success());
    for path in ["pipe", "notes"] {
        let opened = Place::find(folder.path(), path).unwrap().open();
        assert!(matches!(opened, Err(FolderError::NotAFile)), "{path}");
    }
}

#[test]
fn folders_come_first_and_a_link_out_of_the_folder_is_not_one() {
    let outside = folder_with(&[("secret", "value")]);
    let folder = folder_with(&[("src/a", ""), ("Zebra", ""), ("apple", "")]);
    symlink("src", folder.path().join("inside")).unwrap();
    symlink(outside.path(), folder.path().join("outside")).unwrap();
    symlink("nowhere", folder.path().join("broken")).unwrap();
    let expected = [
        ("inside", true),
        ("src", true),
        ("apple", false),
        ("broken", false),
        ("outside", false),
        ("Zebra", false),
    ];
    let expected = expected.map(|(name, is_folder)| (name.to_owned(), is_folder));
    assert_eq!(names(folder.path(), 10), expected);
    assert_eq!(names(folder.path(), 2).len(), 2);
}
