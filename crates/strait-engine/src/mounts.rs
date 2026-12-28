// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Whether a path is on a network filesystem, where SQLite's write-ahead log and its locks
//! can't be trusted: the data directory has to be on a local one (ST-4, ADR 0010).
//!
//! Linux lists what is mounted in `/proc/self/mountinfo`, each with its device and its type,
//! which tells an sshfs from any other FUSE filesystem. macOS says of a path whether its
//! filesystem is local.

use std::path::Path;

use rustix::fs::{Dev, major, minor, stat};

/// The types of Linux's network filesystems, as `mountinfo` names them.
const NETWORK: [&str; 24] = [
    "9p",
    "afs",
    "beegfs",
    "ceph",
    "cifs",
    "coda",
    "davfs",
    "fuse.ceph",
    "fuse.ceph-fuse",
    "fuse.curlftpfs",
    "fuse.gcsfuse",
    "fuse.glusterfs",
    "fuse.juicefs",
    "fuse.rclone",
    "fuse.s3fs",
    "fuse.smbnetfs",
    "fuse.sshfs",
    "glusterfs",
    "lustre",
    "ncpfs",
    "nfs",
    "nfs4",
    "smb3",
    "smbfs",
];

/// The filesystems mounted on this machine.
#[derive(Debug, Clone)]
pub struct Mounts {
    /// What Linux lists, or nothing on a system that has no such list.
    listed: Option<String>,
}

impl Mounts {
    /// What is mounted now.
    pub fn current() -> Mounts {
        Mounts {
            listed: std::fs::read_to_string("/proc/self/mountinfo").ok(),
        }
    }

    /// The mounts `mountinfo` lists, in the form of Linux's own file.
    pub fn listed(mountinfo: &str) -> Mounts {
        Mounts {
            listed: Some(mountinfo.to_string()),
        }
    }

    /// The type of the network filesystem `path` is on, or would be once it is made; `None`
    /// on a local one, and where the system doesn't say.
    pub fn network(&self, path: &Path) -> Option<String> {
        let path = std::path::absolute(path).ok()?;
        let (at, found) = path.ancestors().find_map(|at| Some((at, stat(at).ok()?)))?;
        match &self.listed {
            Some(listed) => type_of(found.st_dev, listed)
                .filter(|of| NETWORK.contains(of))
                .map(str::to_string),
            None => not_local(at),
        }
    }
}

/// The type of the filesystem on `device`. A line reads `<id> <parent> <major>:<minor> …`,
/// then ` - <type> <source> <options>`.
fn type_of(device: Dev, mountinfo: &str) -> Option<&str> {
    let device = format!("{}:{}", major(device), minor(device));
    mountinfo.lines().find_map(|line| {
        let (mount, filesystem) = line.split_once(" - ")?;
        (mount.split(' ').nth(2)? == device).then(|| filesystem.split(' ').next())?
    })
}

#[cfg(target_vendor = "apple")]
fn not_local(path: &Path) -> Option<String> {
    /// `MNT_LOCAL` of `sys/mount.h`: the filesystem is stored locally.
    const LOCAL: u32 = 0x1000;
    let found = rustix::fs::statfs(path).ok()?;
    if found.f_flags & LOCAL != 0 {
        return None;
    }
    let name = found.f_fstypename.iter().take_while(|byte| **byte != 0);
    Some(name.map(|byte| char::from(*byte as u8)).collect())
}

#[cfg(not(target_vendor = "apple"))]
fn not_local(_: &Path) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines as Linux writes them: a root on btrfs, an NFS mount, a CIFS one with a space in
    /// its path, and two FUSE ones, of which one is over SSH.
    const LISTED: &str = r"21 1 0:19 / / rw,relatime shared:1 - btrfs /dev/nvme0n1p2 rw,ssd
88 21 0:51 / /mnt/nas rw,relatime shared:44 - nfs4 nas:/export rw,vers=4.2,hard,proto=tcp
91 21 0:53 / /mnt/my\040share rw,relatime - cifs //nas/share rw,vers=3.1.1
94 21 0:57 / /home/ada/remote rw,nosuid,nodev - fuse.sshfs ada@host: rw,user_id=1000
95 21 0:58 / /home/ada/archive rw,nosuid,nodev - fuse.archivemount archive rw
97 21 259:1 / /boot rw,relatime shared:50 master:3 - vfat /dev/nvme0n1p1 rw
";

    #[test]
    fn a_device_has_the_type_its_mount_lists() {
        let device = |major, minor| rustix::fs::makedev(major, minor);
        for (major, minor, of) in [
            (0, 51, "nfs4"),
            (0, 53, "cifs"),
            (0, 57, "fuse.sshfs"),
            (259, 1, "vfat"),
        ] {
            assert_eq!(type_of(device(major, minor), LISTED), Some(of));
        }
        assert_eq!(type_of(device(0, 5), LISTED), None, "a subvolume, unlisted");
    }

    #[test]
    fn a_path_is_on_the_filesystem_of_its_nearest_directory() {
        let dir = tempfile::tempdir().unwrap();
        let device = stat(dir.path()).unwrap().st_dev;
        let (major, minor) = (major(device), minor(device));
        let mounted = |of: &str| {
            let line = format!("40 21 {major}:{minor} / /srv rw - {of} server:/srv rw\n");
            Mounts::listed(&line)
        };
        for path in [dir.path().to_path_buf(), dir.path().join("not/yet/made")] {
            for network in ["nfs", "nfs4", "cifs", "smb3", "fuse.sshfs", "9p"] {
                let found = mounted(network).network(&path);
                assert_eq!(found.as_deref(), Some(network));
            }
            for local in ["ext4", "btrfs", "tmpfs", "overlay", "fuse.archivemount"] {
                assert_eq!(mounted(local).network(&path), None, "{local}");
            }
        }
    }
}
