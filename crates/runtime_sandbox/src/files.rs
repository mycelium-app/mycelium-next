use std::{
    ffi::OsString,
    fs, io,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};

use rustix::{
    fs::{Access, access},
    process::geteuid,
};

/// Programs and system settings, which no agent may change. `nono` refuses to run a
/// command rule whose program the agent could replace, and an agent that could lift its
/// own limits.
pub const SYSTEM_ROOTS: [&str; 9] = [
    "/bin", "/boot", "/etc", "/lib", "/lib64", "/nix", "/sbin", "/sys", "/usr",
];

/// Covered one by one by the system files every sandbox gets.
const KERNEL_ROOTS: [&str; 2] = ["/dev", "/proc"];

/// As many as the kernel follows.
const MOST_LINKS: usize = 40;

/// `nono` makes and removes these in the temporary folder while chats start.
const BROWSER_FOLDERS: &str = "nono-browser-";

/// Where pnpm keeps the locks of its stores, whatever `TMPDIR` says. It installs
/// nothing without them. A link or somebody else's folder is never returned.
pub fn pnpm_locks() -> Option<PathBuf> {
    let user = geteuid().as_raw();
    let folder = PathBuf::from(format!("/tmp/pnpm-store-operation-locks-{user}"));
    if on_path("pnpm").is_some() {
        let _ = fs::DirBuilder::new().mode(0o700).create(&folder);
    }

    let found = fs::symlink_metadata(&folder).ok()?;

    (found.is_dir() && found.uid() == user).then_some(folder)
}

/// Every link on the way to a program, and then the program, also if it is missing.
/// The folder of each is free of links.
pub fn steps_to(program: &Path) -> Vec<PathBuf> {
    let parts = |path: &Path| -> Vec<OsString> {
        let parts = path.components().rev();
        parts.map(|part| part.as_os_str().to_owned()).collect()
    };
    let mut links = Vec::new();
    let mut place = PathBuf::new();
    let mut left = parts(program);
    while let Some(part) = left.pop() {
        if part == ".." {
            place.pop();
            continue;
        }

        if part == "." {
            continue;
        }

        place.push(part);
        if links.len() < MOST_LINKS
            && let Ok(target) = place.read_link()
        {
            links.push(place.clone());
            place.pop();
            left.extend(parts(&target));
        }
    }

    links.push(place);
    links
}

pub fn graphics_devices() -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir("/dev")? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("nvidia") || ["dri", "dxg", "kfd"].contains(&name.as_ref()) {
            found.push(entry.path());
        }
    }

    Ok(found)
}

/// `nono` watches the programs of a chat itself if they may use one of these.
pub fn has_nvidia() -> io::Result<bool> {
    let devices = graphics_devices()?;

    Ok(devices
        .iter()
        .any(|device| device.to_string_lossy().starts_with("/dev/nvidia")))
}

/// Everything on the machine that this user can read, except `hidden`.
///
/// The sandbox can only add access, so a folder that holds something hidden is
/// replaced by what else is in it. Files created in such a folder later stay
/// out of reach.
pub fn whole_machine(hidden: &[PathBuf]) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    collect(Path::new("/"), hidden, &mut found)?;

    Ok(found)
}

fn collect(folder: &Path, hidden: &[PathBuf], found: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        let skipped = hidden.contains(&path)
            || KERNEL_ROOTS.iter().any(|root| path == Path::new(root))
            || entry
                .file_name()
                .to_string_lossy()
                .starts_with(BROWSER_FOLDERS)
            || !(kind.is_dir() || kind.is_file())
            || access(&path, Access::READ_OK).is_err();
        if skipped {
            continue;
        }

        if hidden.iter().any(|other| other.starts_with(&path)) {
            collect(&path, hidden, found)?;
        } else {
            found.push(path);
        }
    }

    Ok(())
}

/// The places outside the `hidden` folders where something in them can be found too.
pub fn second_places(hidden: &[&PathBuf], mounts: &str) -> Vec<PathBuf> {
    hidden
        .iter()
        .flat_map(|folder| other_places(folder, mounts))
        .filter(|place| !hidden.iter().any(|folder| place.starts_with(folder)))
        .collect()
}

/// Where else a folder, or a part of it, can be found because its file system is
/// mounted more than once. `text` is what `/proc/self/mountinfo` holds.
fn other_places(folder: &Path, text: &str) -> Vec<PathBuf> {
    let mounts = mounts(text);
    let holds_folder = |mount: &&Mount<'_>| folder.starts_with(&mount.place);
    let own = mounts
        .iter()
        .filter(holds_folder)
        .max_by_key(|mount| mount.place.components().count());
    let Some(own) = own else {
        return Vec::new();
    };

    let within = folder.strip_prefix(&own.place).unwrap_or(folder);
    let source = own.root.join(within);
    let same_device = mounts.iter().filter(|other| other.device == own.device);
    let places = same_device.filter_map(|Mount { root, place, .. }| {
        if root.starts_with(&source) {
            return Some(place.clone());
        }

        let rest = source.strip_prefix(root).ok()?;

        Some(place.components().chain(rest.components()).collect())
    });

    let below = mounts
        .iter()
        .filter(|Mount { place, .. }| place != folder && place.starts_with(folder))
        .flat_map(|Mount { place, .. }| other_places(place, text));

    places
        .filter(|place| place != folder)
        .chain(below)
        .collect()
}

pub struct Mount<'a> {
    pub id: u64,
    /// The mount that this one is on.
    pub parent: u64,
    pub device: &'a str,
    /// The folder on the device.
    pub root: PathBuf,
    pub place: PathBuf,
}

/// The mounts in a `mountinfo` file.
pub fn mounts(text: &str) -> Vec<Mount<'_>> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split(' ');

            Some(Mount {
                id: fields.next()?.parse().ok()?,
                parent: fields.next()?.parse().ok()?,
                device: fields.next()?,
                root: unescaped(fields.next()?),
                place: unescaped(fields.next()?),
            })
        })
        .collect()
}

/// The kernel writes a space, tab, line end or backslash as three octal digits.
fn unescaped(field: &str) -> PathBuf {
    let codes = [
        ("\\040", " "),
        ("\\011", "\t"),
        ("\\012", "\n"),
        ("\\134", "\\"),
    ];

    codes
        .iter()
        .fold(field.to_owned(), |text, (code, real)| {
            text.replace(code, real)
        })
        .into()
}

pub fn is_system(path: &Path) -> bool {
    SYSTEM_ROOTS.iter().any(|root| path.starts_with(root))
}

/// The program a shell would start for `name`.
pub fn on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|folder| folder.join(name))
        .find(|program| program.is_file() && access(program, Access::EXEC_OK).is_ok())
}

pub fn is_on_path(folder: &Path) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|entry| entry == folder))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn a_folder_is_found_wherever_it_is_mounted() {
        let mounts = "\
29 1 8:1 / / rw - ext4 /dev/a rw
30 29 8:1 /srv/data /mnt/copy\\040of\\040data rw - ext4 /dev/a rw
31 29 8:1 /srv/data/runtime/logins /mnt/logins rw - ext4 /dev/a rw
32 29 8:1 /srv/other /mnt/other rw - ext4 /dev/a rw
33 29 8:2 / /home rw - ext4 /dev/b rw
34 29 8:2 / /mnt/homes rw - ext4 /dev/b rw
35 29 8:3 / /srv/vault/logins rw - ext4 /dev/c rw
36 29 8:3 / /mnt/disk rw - ext4 /dev/c rw
";

        assert_eq!(
            other_places(Path::new("/srv/data/runtime"), mounts),
            [
                PathBuf::from("/mnt/copy of data/runtime"),
                PathBuf::from("/mnt/logins")
            ]
        );
        assert_eq!(
            other_places(Path::new("/home/sam/runtime"), mounts),
            [PathBuf::from("/mnt/homes/sam/runtime")]
        );
        assert_eq!(
            other_places(Path::new("/srv/vault"), mounts),
            [PathBuf::from("/mnt/disk")]
        );
        assert!(other_places(Path::new("/srv/runtime"), mounts).is_empty());
    }

    #[test]
    fn a_mount_inside_a_hidden_folder_is_no_second_place() {
        let mounts = "\
29 1 8:1 / / rw - ext4 /dev/a rw
30 29 8:3 /vault /srv/runtime rw - ext4 /dev/c rw
31 30 8:3 /vault/chats /srv/runtime/chats rw - ext4 /dev/c rw
32 29 8:3 /vault/chats /mnt/chats rw - ext4 /dev/c rw
";

        let mut found = second_places(&[&PathBuf::from("/srv/runtime")], mounts);

        found.dedup();
        assert_eq!(found, [PathBuf::from("/mnt/chats")]);
    }

    #[test]
    fn every_link_to_a_program_is_a_step() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("versions/2")).unwrap();
        fs::create_dir(root.join("bin")).unwrap();
        symlink("./2", root.join("versions/latest")).unwrap();
        symlink("../versions/latest/git", root.join("bin/git")).unwrap();
        symlink(root.join("loop"), root.join("loop")).unwrap();

        assert_eq!(
            steps_to(&root.join("bin/git")),
            [
                root.join("bin/git"),
                root.join("versions/latest"),
                root.join("versions/2/git"),
            ]
        );
        assert_eq!(steps_to(&root.join("missing")), [root.join("missing")]);
        assert_eq!(
            steps_to(&root.join("loop")).last(),
            Some(&root.join("loop"))
        );
    }

    #[test]
    fn a_hidden_folder_is_left_out_and_its_neighbours_are_kept() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("a/hidden")).unwrap();
        fs::create_dir_all(root.join("a/shown")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        fs::create_dir_all(root.join("nono-browser-1")).unwrap();
        let mut found = Vec::new();

        collect(&root, &[root.join("a/hidden")], &mut found).unwrap();

        found.sort();
        assert_eq!(found, [root.join("a/shown"), root.join("b")]);
    }
}
