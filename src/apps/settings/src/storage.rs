//! Read-only map of physical disks, their partitions and mounted filesystems.

use super::*;
use std::collections::{BTreeMap, HashMap};
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Inventory {
    pub disks: Vec<Disk>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disk {
    pub name: String,
    pub model: String,
    pub removable: bool,
    pub partitions: Vec<Partition>,
}

/// A partition (or a disk with a filesystem on all of it), its size, and
/// its use when mounted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partition {
    pub name: String,
    pub mountpoint: Option<String>,
    /// Its size on the drive, known whether it is mounted or not.
    pub total_bytes: u64,
    pub used_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Mount {
    devno: String,
    mountpoint: String,
}

#[derive(Debug)]
struct BlockNode {
    name: String,
    parent: String,
    is_partition: bool,
    path: PathBuf,
}

/// The drives as the kernel sees them. `MATTE_STORAGE_ROOT` stands in for
/// the system's (`sys/class/block`, `sys/dev/block` and `mountinfo` in
/// it), for tests.
pub fn scan() -> Inventory {
    if let Some(root) = std::env::var_os("MATTE_STORAGE_ROOT") {
        let root = Path::new(&root);
        return scan_at(
            &root.join("sys/class/block"),
            &root.join("sys/dev/block"),
            &root.join("mountinfo"),
        );
    }
    scan_at(
        Path::new("/sys/class/block"),
        Path::new("/sys/dev/block"),
        Path::new("/proc/self/mountinfo"),
    )
}

fn scan_at(class_block: &Path, dev_block: &Path, mountinfo: &Path) -> Inventory {
    let mounts = std::fs::read_to_string(mountinfo)
        .map(|s| parse_mountinfo(&s))
        .unwrap_or_default();
    let mut by_device: HashMap<String, Vec<Mount>> = HashMap::new();
    for mount in mounts {
        if let Some(name) = block_name(dev_block, &mount.devno) {
            by_device.entry(name).or_default().push(mount);
        }
    }

    let Ok(entries) = std::fs::read_dir(class_block) else {
        return Inventory::default();
    };
    let mut nodes = BTreeMap::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(path) = std::fs::canonicalize(entry.path()) else {
            continue;
        };
        // Nothing in it (an empty card reader slot, a drive without a
        // disc): not storage to show.
        if virtual_block(&name, &path) || read_number(&entry.path().join("size")) == 0 {
            continue;
        }
        let is_partition = entry.path().join("partition").exists();
        let parent = if is_partition {
            path.parent()
                .and_then(Path::file_name)
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| name.clone())
        } else {
            name.clone()
        };
        nodes.insert(
            name.clone(),
            BlockNode {
                name,
                parent,
                is_partition,
                path,
            },
        );
    }

    let mut disks = Vec::new();
    for node in nodes.values().filter(|n| !n.is_partition) {
        let mut partitions = nodes
            .values()
            .filter(|p| p.is_partition && p.parent == node.name)
            .map(|part| partition(part, &by_device))
            .collect::<Vec<_>>();
        if partitions.is_empty() {
            // Some filesystems (notably removable media) occupy the whole disk.
            partitions.push(partition(node, &by_device));
        }
        partitions.sort_by(|a, b| natural_device_order(&a.name, &b.name));
        disks.push(Disk {
            name: node.name.clone(),
            model: disk_model(node),
            removable: read_number(&node.path.join("removable")) != 0
                || node.path.ancestors().any(|parent| {
                    std::fs::read_link(parent.join("subsystem"))
                        .is_ok_and(|subsystem| subsystem.ends_with("usb"))
                }),
            partitions,
        });
    }
    disks.sort_by(|a, b| natural_device_order(&a.name, &b.name));
    Inventory { disks }
}

fn partition(node: &BlockNode, by_device: &HashMap<String, Vec<Mount>>) -> Partition {
    // `size` counts 512-byte sectors, whatever the drive's own sector size.
    let total_bytes = read_number(&node.path.join("size")).saturating_mul(512);
    let Some(mount) = by_device.get(&node.name).and_then(|v| preferred_mount(v)) else {
        return Partition {
            name: node.name.clone(),
            mountpoint: None,
            total_bytes,
            used_bytes: None,
            free_bytes: None,
        };
    };
    let (used_bytes, free_bytes) = filesystem_usage(Path::new(&mount.mountpoint)).unzip();
    Partition {
        name: node.name.clone(),
        mountpoint: Some(mount.mountpoint.clone()),
        total_bytes,
        used_bytes,
        free_bytes,
    }
}

fn preferred_mount(mounts: &[Mount]) -> Option<&Mount> {
    mounts
        .iter()
        .find(|m| m.mountpoint == "/data")
        .or_else(|| mounts.iter().find(|m| m.mountpoint == "/"))
        .or_else(|| {
            mounts
                .iter()
                .find(|m| m.mountpoint.starts_with("/run/media/"))
        })
        .or_else(|| mounts.first())
}

fn parse_mountinfo(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|line| {
            let (left, _) = line.split_once(" - ")?;
            let fields: Vec<_> = left.split_whitespace().collect();
            Some(Mount {
                devno: fields.get(2)?.to_string(),
                mountpoint: unescape_mount(fields.get(4)?),
            })
        })
        .collect()
}

fn unescape_mount(s: &str) -> String {
    s.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

fn block_name(dev_block: &Path, devno: &str) -> Option<String> {
    std::fs::canonicalize(dev_block.join(devno))
        .ok()?
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
}

/// Block devices that aren't a drive's storage: virtual ones, optical
/// drives (the Discs app's), and an eMMC's boot and RPMB areas.
fn virtual_block(name: &str, path: &Path) -> bool {
    name.starts_with("loop")
        || name.starts_with("sr")
        || (name.starts_with("mmcblk") && (name.contains("boot") || name.contains("rpmb")))
        || name.starts_with("ram")
        || name.starts_with("zram")
        || name.starts_with("dm-")
        || (name.starts_with("md")
            && name.len() > 2
            && name[2..].bytes().all(|byte| byte.is_ascii_digit()))
        || path.components().any(|c| c.as_os_str() == "virtual")
}

fn read_number(path: &Path) -> u64 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

fn disk_model(node: &BlockNode) -> String {
    let device = node.path.join("device");
    let model = std::fs::read_to_string(device.join("model"))
        .or_else(|_| std::fs::read_to_string(device.join("name")))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let vendor = std::fs::read_to_string(device.join("vendor"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    match (vendor, model) {
        (Some(v), Some(m)) => format!("{v} {m}"),
        (_, Some(m)) => m,
        _ => String::new(),
    }
}

/// A mounted filesystem's used and available bytes.
fn filesystem_usage(path: &Path) -> Option<(u64, u64)> {
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    let block_size = if stat.f_frsize == 0 {
        stat.f_bsize
    } else {
        stat.f_frsize
    } as u64;
    let total = block_size.saturating_mul(stat.f_blocks as u64);
    let free = block_size.saturating_mul(stat.f_bfree as u64);
    let available = block_size.saturating_mul(stat.f_bavail as u64);
    Some((total.saturating_sub(free), available))
}

fn natural_device_order(a: &str, b: &str) -> std::cmp::Ordering {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let (mut end_a, mut end_b) = (i, j);
            while end_a < a.len() && a[end_a].is_ascii_digit() {
                end_a += 1;
            }
            while end_b < b.len() && b[end_b].is_ascii_digit() {
                end_b += 1;
            }
            let number_a = std::str::from_utf8(&a[i..end_a])
                .unwrap()
                .parse::<u64>()
                .unwrap_or(u64::MAX);
            let number_b = std::str::from_utf8(&b[j..end_b])
                .unwrap()
                .parse::<u64>()
                .unwrap_or(u64::MAX);
            match number_a.cmp(&number_b) {
                std::cmp::Ordering::Equal => {}
                other => return other,
            }
            i = end_a;
            j = end_b;
        } else {
            match a[i].cmp(&b[j]) {
                std::cmp::Ordering::Equal => {}
                other => return other,
            }
            i += 1;
            j += 1;
        }
    }
    a.len().cmp(&b.len())
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1000.0 && unit < UNITS.len() - 1 {
        size /= 1000.0;
        unit += 1;
    }
    format!("{size:.1} {}", UNITS[unit])
}

/// What the Storage page's card says about the internal storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Summary {
    /// The internal partitions' sizes added up.
    pub total: u64,
    /// What can still be written: the system's own partitions are left
    /// out (read-only, their free space is nobody's).
    pub free: u64,
    /// What the apps take, once every one is measured.
    pub apps: Option<u64>,
}

/// A drive the viewer plugged in: removable, or holding one of devd's
/// volumes.
fn is_external(disk: &Disk, volumes: &[Volume]) -> bool {
    disk.removable
        || disk
            .partitions
            .iter()
            .any(|partition| volumes.iter().any(|volume| volume.id == partition.name))
}

/// The internal storage, `apps` taking what the apps measured.
pub fn internal_summary(inventory: &Inventory, volumes: &[Volume], apps: Option<u64>) -> Summary {
    let mut summary = Summary {
        apps,
        ..Summary::default()
    };
    let partitions = inventory
        .disks
        .iter()
        .filter(|disk| !is_external(disk, volumes))
        .flat_map(|disk| &disk.partitions);
    for partition in partitions {
        summary.total = summary.total.saturating_add(partition.total_bytes);
        // An unmounted partition (the inactive A/B slot) counts as used.
        if !matches!(
            partition.mountpoint.as_deref(),
            Some("/" | "/boot" | "/boot/efi")
        ) {
            summary.free = summary
                .free
                .saturating_add(partition.free_bytes.unwrap_or(0));
        }
    }
    summary.free = summary.free.min(summary.total);
    summary
}

/// The card: "X free of Y", its bar and legend. Until the apps are
/// measured, what's taken is one Used segment.
pub(super) fn summary_data(summary: &Summary) -> StorageOverviewData {
    if summary.total == 0 {
        return StorageOverviewData {
            title: "Internal storage".into(),
            segments: Rc::new(VecModel::<StorageSegment>::default()).into(),
        };
    }
    let used = summary.total - summary.free;
    let parts: Vec<(&str, i32, u64)> = match summary.apps.map(|apps| apps.min(used)) {
        Some(apps) => vec![
            ("System", 0, used - apps),
            ("Apps", 1, apps),
            ("Free", 3, summary.free),
        ],
        None => vec![("Used", 0, used), ("Free", 3, summary.free)],
    };
    let mut offset = 0.0;
    let segments = parts
        .into_iter()
        .map(|(label, category, size)| {
            let fraction = (size as f64 / summary.total as f64) as f32;
            let segment = StorageSegment {
                label: label.into(),
                amount: format_size(size).into(),
                category,
                offset,
                fraction,
            };
            offset += fraction;
            segment
        })
        .collect::<Vec<_>>();
    StorageOverviewData {
        title: format!(
            "{} free of {}",
            format_size(summary.free),
            format_size(summary.total)
        )
        .into(),
        segments: Rc::new(VecModel::from(segments)).into(),
    }
}

/// The drives plugged in: a name (volume label, else model) and how full
/// it is ("X free of Y"), or its size when nothing on it is readable.
pub fn external_drives(inventory: &Inventory, volumes: &[Volume]) -> Vec<(String, String)> {
    let mut drives = Vec::new();
    for disk in inventory
        .disks
        .iter()
        .filter(|disk| is_external(disk, volumes))
    {
        let name = disk
            .partitions
            .iter()
            .find_map(|partition| volumes.iter().find(|volume| volume.id == partition.name))
            .and_then(|volume| volume.label.clone())
            .or_else(|| (!disk.model.is_empty()).then(|| disk.model.clone()))
            .unwrap_or_else(|| format!("USB drive {}", drives.len() + 1));
        let size = disk.partitions.iter().fold(0u64, |size, partition| {
            size.saturating_add(partition.total_bytes)
        });
        let free = disk
            .partitions
            .iter()
            .filter_map(|partition| partition.free_bytes)
            .reduce(u64::saturating_add);
        let value = match free {
            Some(free) => format!("{} free of {}", format_size(free), format_size(size)),
            None => format_size(size),
        };
        drives.push((name, value));
    }
    drives
}

/// The apps the Storage page lists: by name while any is unmeasured
/// (`sizes` None), so nothing moves under the focus; then largest first.
/// Apps that didn't load take no space of their own: left out.
pub fn app_order<'a>(
    apps: &'a [matte_app::AppInfo],
    sizes: Option<&HashMap<String, u64>>,
) -> Vec<&'a matte_app::AppInfo> {
    let mut list: Vec<_> = apps.iter().filter(|app| app.error.is_none()).collect();
    list.sort_by_cached_key(|app| app.name.to_lowercase());
    if let Some(sizes) = sizes {
        // Stable: equal sizes stay by name.
        list.sort_by_key(|app| std::cmp::Reverse(sizes.get(&app.id).copied().unwrap_or(0)));
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;

    #[test]
    fn mountinfo_decodes_paths_and_device_numbers() {
        let mounts = parse_mountinfo(
            "24 1 8:17 / /run/media/My\\040Drive rw,nosuid - exfat /dev/sdb1 rw\n25 1 8:2 / /data ro,relatime - ext4 /dev/sda2 ro",
        );
        assert_eq!(mounts.len(), 2);
        assert_eq!(mounts[0].mountpoint, "/run/media/My Drive");
        assert_eq!(mounts[0].devno, "8:17");
        assert_eq!(mounts[1].mountpoint, "/data");
    }

    #[test]
    fn capacity_formatting_uses_decimal_units_and_keeps_bytes_readable() {
        assert_eq!(format_size(752), "752 B");
        assert_eq!(format_size(1_500_000_000), "1.5 GB");
        assert_eq!(format_size(2_000_000_000_000), "2.0 TB");
    }

    #[test]
    fn partition_order_compares_partition_numbers_naturally() {
        assert_eq!(
            natural_device_order("nvme0n1p2", "nvme0n1p10"),
            std::cmp::Ordering::Less
        );
    }

    fn part(name: &str, mountpoint: Option<&str>, total: u64, free: Option<u64>) -> Partition {
        Partition {
            name: name.into(),
            mountpoint: mountpoint.map(Into::into),
            total_bytes: total,
            used_bytes: free.map(|free| total - free),
            free_bytes: free,
        }
    }

    fn internal(partitions: Vec<Partition>) -> Disk {
        Disk {
            name: "vda".into(),
            model: "Example".into(),
            removable: false,
            partitions,
        }
    }

    fn app(id: &str, name: &str) -> matte_app::AppInfo {
        matte_app::AppInfo {
            id: id.into(),
            name: name.into(),
            version: "1.0".into(),
            source: matte_app::AppSource::Installed,
            dir: String::new(),
            icon: None,
            handles: vec![],
            default_for: vec![],
            running: false,
            channels: 0,
            live_tv: false,
            live_channels: 0,
            error: None,
        }
    }

    #[test]
    fn summary_counts_free_space_outside_the_system() {
        let inventory = Inventory {
            disks: vec![internal(vec![
                part("vda1", Some("/"), 100, Some(60)),
                part("vda2", Some("/data"), 800, Some(500)),
                part("vda3", None, 100, None),
            ])],
        };
        let summary = internal_summary(&inventory, &[], None);
        assert_eq!(
            summary,
            Summary {
                total: 1000,
                free: 500,
                apps: None
            }
        );
        let card = summary_data(&summary);
        assert_eq!(card.title.as_str(), "500 B free of 1.0 KB");
        let segments: Vec<_> = card.segments.iter().collect();
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].label.as_str(), "Used");
        assert_eq!(segments[0].amount.as_str(), "500 B");
        assert_eq!(segments[1].label.as_str(), "Free");
        assert_eq!(segments[1].offset, 0.5);
    }

    #[test]
    fn summary_splits_used_into_system_and_apps() {
        let summary = Summary {
            total: 1000,
            free: 400,
            apps: Some(150),
        };
        let segments: Vec<_> = summary_data(&summary).segments.iter().collect();
        let labels: Vec<_> = segments.iter().map(|s| s.label.to_string()).collect();
        assert_eq!(labels, ["System", "Apps", "Free"]);
        assert_eq!(segments[0].amount.as_str(), "450 B");
        assert_eq!(segments[1].category, 1);
        assert_eq!(segments[1].fraction, 0.15);
        // Apps can't take more than what's used.
        let full = Summary {
            apps: Some(5000),
            ..summary
        };
        let segments: Vec<_> = summary_data(&full).segments.iter().collect();
        assert_eq!(segments[0].amount.as_str(), "0 B");
        assert_eq!(segments[1].amount.as_str(), "600 B");
    }

    #[test]
    fn external_drive_shows_free_of_size() {
        let usb = Disk {
            name: "sdb".into(),
            model: "SanDisk Extreme".into(),
            removable: true,
            partitions: vec![part(
                "sdb1",
                Some("/run/media/usb"),
                2_000_000_000,
                Some(1_500_000_000),
            )],
        };
        let empty = Disk {
            name: "sdc".into(),
            model: String::new(),
            removable: true,
            partitions: vec![part("sdc1", None, 8_000_000_000, None)],
        };
        let inventory = Inventory {
            disks: vec![internal(vec![]), usb, empty],
        };
        assert_eq!(
            external_drives(&inventory, &[]),
            [
                (
                    "SanDisk Extreme".to_string(),
                    "1.5 GB free of 2.0 GB".to_string()
                ),
                ("USB drive 2".to_string(), "8.0 GB".to_string()),
            ]
        );
        // The USB drives aren't internal storage.
        assert_eq!(internal_summary(&inventory, &[], None).total, 0);
    }

    #[test]
    fn apps_stay_alphabetical_until_all_are_measured() {
        let mut broken = app("c", "Broken");
        broken.error = Some("bad manifest".into());
        let apps = [app("z", "zebra"), app("a", "Alpha"), broken];
        let names: Vec<_> = app_order(&apps, None)
            .iter()
            .map(|a| a.name.as_str())
            .collect();
        assert_eq!(names, ["Alpha", "zebra"]);
    }

    #[test]
    fn apps_sort_largest_first() {
        let apps = [app("a", "Alpha"), app("b", "Beta"), app("c", "Gamma")];
        let sizes = HashMap::from([
            ("a".to_string(), 10),
            ("b".to_string(), 30),
            ("c".to_string(), 10),
        ]);
        let names: Vec<_> = app_order(&apps, Some(&sizes))
            .iter()
            .map(|a| a.name.as_str())
            .collect();
        assert_eq!(names, ["Beta", "Alpha", "Gamma"]);
    }
    #[test]
    fn scan_groups_a_mounted_partition_under_its_parent_disk() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!("matte-storage-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let devices = root.join("devices/nvme0n1");
        let partition = devices.join("nvme0n1p1");
        let class = root.join("sys/class/block");
        let devnos = root.join("sys/dev/block");
        let mounted = root.join("mounts/data");
        for dir in [
            devices.join("device"),
            partition.clone(),
            class.clone(),
            devnos.clone(),
            mounted.clone(),
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(devices.join("size"), "100\n").unwrap();
        std::fs::write(devices.join("removable"), "0\n").unwrap();
        std::fs::write(devices.join("device/model"), "Example NVMe\n").unwrap();
        std::fs::write(partition.join("size"), "80\n").unwrap();
        std::fs::write(partition.join("partition"), "1\n").unwrap();
        symlink(&devices, class.join("nvme0n1")).unwrap();
        symlink(&partition, class.join("nvme0n1p1")).unwrap();
        symlink(&partition, devnos.join("259:1")).unwrap();
        std::fs::write(
            root.join("mountinfo"),
            format!(
                "24 1 259:1 / {} rw,relatime - ext4 /dev/nvme0n1p1 rw\n",
                mounted.display()
            ),
        )
        .unwrap();

        let inventory = scan_at(&class, &devnos, &root.join("mountinfo"));
        assert_eq!(inventory.disks.len(), 1);
        let disk = &inventory.disks[0];
        assert_eq!(disk.name, "nvme0n1");
        assert_eq!(disk.model, "Example NVMe");
        assert_eq!(disk.partitions.len(), 1);
        let partition = &disk.partitions[0];
        assert_eq!(partition.name, "nvme0n1p1");
        assert_eq!(
            partition.mountpoint.as_deref(),
            Some(mounted.to_str().unwrap())
        );
        assert!(partition.used_bytes.is_some());
        assert!(partition.free_bytes.is_some());

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn empty_slots_optical_drives_and_emmc_boot_areas_are_not_storage() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!("matte-storage-skip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let class = root.join("sys/class/block");
        let devnos = root.join("sys/dev/block");
        std::fs::create_dir_all(&class).unwrap();
        std::fs::create_dir_all(&devnos).unwrap();
        // name, sectors, removable
        for (name, size, removable) in [
            ("sda", "1000", "0"),
            ("sdb", "0", "1"),
            ("sr0", "2000", "1"),
            ("mmcblk0", "1000", "0"),
            ("mmcblk0boot0", "100", "0"),
            ("mmcblk0rpmb", "100", "0"),
        ] {
            let dir = root.join("devices").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("size"), size).unwrap();
            std::fs::write(dir.join("removable"), removable).unwrap();
            symlink(&dir, class.join(name)).unwrap();
        }
        std::fs::write(root.join("mountinfo"), "").unwrap();

        let inventory = scan_at(&class, &devnos, &root.join("mountinfo"));
        let names: Vec<_> = inventory.disks.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["mmcblk0", "sda"]);

        let _ = std::fs::remove_dir_all(root);
    }
}
