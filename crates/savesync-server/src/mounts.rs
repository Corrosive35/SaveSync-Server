use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    pub mount_point: PathBuf,
    pub fs_type: String,
}

impl Mount {
    /// `/mnt/user` d'Unraid (`fuse.shfs`) : verrous SQLite peu fiables.
    pub fn is_fuse(&self) -> bool {
        self.fs_type == "fuse" || self.fs_type.starts_with("fuse.")
    }
}

pub fn parse_mountinfo(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|line| {
            let (before, after) = line.split_once(" - ")?;
            let mount_point = before.split(' ').nth(4)?;
            let fs_type = after.split(' ').next()?;
            Some(Mount {
                mount_point: PathBuf::from(unescape(mount_point)),
                fs_type: fs_type.to_owned(),
            })
        })
        .collect()
}

fn unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 4 <= bytes.len() && bytes[i + 1..i + 4].iter().all(|b| (b'0'..=b'7').contains(b)) {
            let value = (bytes[i + 1] - b'0') * 64 + (bytes[i + 2] - b'0') * 8 + (bytes[i + 3] - b'0');
            out.push(value);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn mount_for<'a>(mounts: &'a [Mount], path: &Path) -> Option<&'a Mount> {
    mounts
        .iter()
        .filter(|mount| path.starts_with(&mount.mount_point))
        .max_by_key(|mount| mount.mount_point.components().count())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountCheck {
    MountPoint(Mount),
    NotAMountPoint(Option<Mount>),
    Unknown,
}

pub fn check(dir: &Path) -> MountCheck {
    let Ok(text) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return MountCheck::Unknown;
    };
    let Ok(canonical) = dir.canonicalize() else {
        return MountCheck::Unknown;
    };
    let mounts = parse_mountinfo(&text);
    match mount_for(&mounts, &canonical) {
        Some(mount) if mount.mount_point == canonical => MountCheck::MountPoint(mount.clone()),
        other => MountCheck::NotAMountPoint(other.cloned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
22 1 0:21 / / rw,relatime - overlay overlay rw,lowerdir=/x
23 22 0:22 / /proc rw - proc proc rw
120 22 0:45 /appdata/savesync /db rw,noatime - fuse.shfs shfs rw,user_id=0
121 22 8:17 /savesync /data rw,noatime - xfs /dev/md1p1 rw
122 121 8:17 /mon\\040dossier /data/mon\\040dossier rw - xfs /dev/md1p1 rw
";

    #[test]
    fn finds_mount_points() {
        let mounts = parse_mountinfo(SAMPLE);
        assert_eq!(mounts.len(), 5);
        let data = mount_for(&mounts, Path::new("/data")).unwrap();
        assert_eq!(data.mount_point, PathBuf::from("/data"));
        assert!(!data.is_fuse());
        let db = mount_for(&mounts, Path::new("/db/savesync.sqlite")).unwrap();
        assert!(db.is_fuse());
        let spaced = mount_for(&mounts, Path::new("/data/mon dossier/x")).unwrap();
        assert_eq!(spaced.mount_point, PathBuf::from("/data/mon dossier"));
        let root = mount_for(&mounts, Path::new("/srv")).unwrap();
        assert_eq!(root.mount_point, PathBuf::from("/"));
        assert_eq!(root.fs_type, "overlay");
    }

    #[test]
    fn unescapes_octal() {
        assert_eq!(unescape("a\\040b\\011c"), "a b\tc");
        assert_eq!(unescape("fin\\04"), "fin\\04");
    }
}
