//! The source of a build: `git archive` of one commit, checked against the
//! size limit on the archive bytes, then unpacked without ever writing
//! outside the target directory.
//!
//! The archive is the POSIX `ustar` format with `pax` extended headers that
//! `git archive --format=tar` writes:
//! <https://git-scm.com/docs/git-archive/2.43.0> and
//! <https://pubs.opengroup.org/onlinepubs/9799919799/utilities/pax.html>.

use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, BufReader, ErrorKind, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, PermissionsExt},
    },
    path::{Component, Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

const BLOCK: usize = 512;
const MIB: u64 = 1024 * 1024;
/// Longest extended header accepted; git only writes paths and link targets.
const MAX_PAX: u64 = 1024 * 1024;
/// Most entries unpacked from one archive, so that millions of empty files
/// cannot exhaust the inodes of the state directory.
const MAX_ENTRIES: usize = 200_000;

/// Writes the tar archive of `commit` to `target` and fails as soon as it
/// grows past `limit` bytes: git is killed and nothing past the limit is
/// stored.
pub(crate) async fn archive(
    git_dir: &Path,
    commit: &str,
    target: &Path,
    limit: u64,
    within: Duration,
) -> Result<(), String> {
    let work = async {
        let mut command = crate::repositories::command();
        command
            .arg("--git-dir")
            .arg(git_dir)
            .args(["archive", "--format=tar", "--end-of-options", commit])
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|error| format!("Failed to start git archive: {error}"))?;
        let mut output = child
            .stdout
            .take()
            .ok_or_else(|| "git archive has no output".to_owned())?;
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)
            .await
            .map_err(|error| format!("Failed to store the source archive: {error}"))?;
        let mut buffer = vec![0; 64 * 1024];
        let mut total: u64 = 0;
        loop {
            let read = output
                .read(&mut buffer)
                .await
                .map_err(|error| format!("Failed to read the source archive: {error}"))?;
            if read == 0 {
                break;
            }
            total += read as u64;
            if total > limit {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err(format!(
                    "Source archive is at least {} MiB, over the {} MiB limit",
                    total.div_ceil(MIB),
                    limit / MIB
                ));
            }
            file.write_all(&buffer[..read])
                .await
                .map_err(|error| format!("Failed to store the source archive: {error}"))?;
        }
        file.flush()
            .await
            .map_err(|error| format!("Failed to store the source archive: {error}"))?;
        let status = child
            .wait()
            .await
            .map_err(|error| format!("Failed to wait for git archive: {error}"))?;
        if !status.success() {
            return Err(format!("Git could not archive commit {commit}"));
        }
        Ok(())
    };
    tokio::time::timeout(within, work)
        .await
        .map_err(|_| "Archiving the source took longer than the build timeout".to_owned())?
}

/// Unpacks the archive at `archive` into the new directory `root`. Absolute
/// paths, `..`, links, special files and paths through a symbolic link are
/// refused, and so is a symbolic link that resolves outside `root`.
pub(crate) fn extract(archive: &Path, root: &Path) -> Result<(), String> {
    fs::DirBuilder::new()
        .mode(0o700)
        .create(root)
        .map_err(|error| format!("Failed to prepare the source directory: {error}"))?;
    let file = File::open(archive)
        .map_err(|error| format!("Failed to open the source archive: {error}"))?;
    let mut reader = BufReader::new(file);
    let mut links = Vec::new();
    unpack(&mut reader, root, &mut links, MAX_ENTRIES).map_err(|error| match error {
        Unpack::Refused(message) => message,
        Unpack::Io(error) => format!("Failed to unpack the source archive: {error}"),
    })?;
    check_links(root, &links)
}

enum Unpack {
    Refused(String),
    Io(io::Error),
}

impl From<io::Error> for Unpack {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

fn refused(message: impl Into<String>) -> Unpack {
    Unpack::Refused(message.into())
}

fn unpack(
    reader: &mut impl Read,
    root: &Path,
    links: &mut Vec<PathBuf>,
    max_entries: usize,
) -> Result<(), Unpack> {
    let mut long_path: Option<Vec<u8>> = None;
    let mut long_link: Option<Vec<u8>> = None;
    let mut entries = 0;
    loop {
        let mut header = [0; BLOCK];
        reader.read_exact(&mut header).map_err(|error| {
            if error.kind() == ErrorKind::UnexpectedEof {
                refused("The source archive is truncated")
            } else {
                error.into()
            }
        })?;
        if header.iter().all(|&byte| byte == 0) {
            return Ok(());
        }
        verify_checksum(&header)?;
        let size = octal(&header[124..136])?;
        let kind = header[156];
        match kind {
            b'x' => {
                if size > MAX_PAX {
                    return Err(refused("The source archive has an oversized header"));
                }
                let data = read_padded(reader, size)?;
                for (key, value) in pax_records(&data)? {
                    match key {
                        b"path" => long_path = Some(value.to_vec()),
                        b"linkpath" => long_link = Some(value.to_vec()),
                        _ => {}
                    }
                }
                continue;
            }
            b'g' => {
                skip_padded(reader, size)?;
                continue;
            }
            _ => {}
        }
        entries += 1;
        if entries > max_entries {
            return Err(refused(format!(
                "The source archive holds more than {max_entries} entries"
            )));
        }
        let name = long_path.take().unwrap_or_else(|| ustar_name(&header));
        let target = long_link
            .take()
            .unwrap_or_else(|| field(&header[157..257]).to_vec());
        let relative = relative_path(&name)?;
        let path = root.join(&relative);
        match kind {
            b'0' | 0 | b'7' => {
                let mode = octal(&header[100..108])?;
                create_parents(root, &relative)?;
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                    .map_err(|error| entry_error(&relative, error))?;
                let copied = io::copy(&mut reader.take(size), &mut file)?;
                if copied != size {
                    return Err(refused("The source archive is truncated"));
                }
                let mode = if mode & 0o111 == 0 { 0o644 } else { 0o755 };
                file.set_permissions(fs::Permissions::from_mode(mode))?;
                skip_padding(reader, size)?;
            }
            b'5' => {
                create_parents(root, &relative)?;
                create_directory(&path, &relative)?;
                skip_padded(reader, size)?;
            }
            b'2' => {
                let target = OsStr::from_bytes(&target);
                if !lexically_inside(&relative, Path::new(target)) {
                    return Err(refused(format!(
                        "The link {} points outside the repository",
                        relative.display()
                    )));
                }
                create_parents(root, &relative)?;
                std::os::unix::fs::symlink(target, &path)
                    .map_err(|error| entry_error(&relative, error))?;
                links.push(relative);
                skip_padded(reader, size)?;
            }
            _ => {
                return Err(refused(format!(
                    "The source archive holds an unsupported entry {}",
                    relative.display()
                )));
            }
        }
    }
}

fn entry_error(relative: &Path, error: io::Error) -> Unpack {
    if error.kind() == ErrorKind::AlreadyExists {
        refused(format!(
            "The source archive holds {} twice",
            relative.display()
        ))
    } else {
        error.into()
    }
}

fn verify_checksum(header: &[u8; BLOCK]) -> Result<(), Unpack> {
    let expected = octal(&header[148..156])?;
    let actual: u64 = header
        .iter()
        .enumerate()
        .map(|(index, &byte)| {
            if (148..156).contains(&index) {
                u64::from(b' ')
            } else {
                u64::from(byte)
            }
        })
        .sum();
    if expected == actual {
        Ok(())
    } else {
        Err(refused("The source archive is corrupt"))
    }
}

fn octal(raw: &[u8]) -> Result<u64, Unpack> {
    let digits = field(raw);
    let digits = digits.trim_ascii();
    if digits.is_empty() {
        return Ok(0);
    }
    digits.iter().try_fold(0u64, |value, &byte| {
        if (b'0'..=b'7').contains(&byte) {
            value
                .checked_mul(8)
                .map(|value| value + u64::from(byte - b'0'))
                .ok_or_else(|| refused("The source archive is corrupt"))
        } else {
            Err(refused("The source archive is corrupt"))
        }
    })
}

/// A NUL-terminated header field.
fn field(raw: &[u8]) -> &[u8] {
    raw.iter()
        .position(|&byte| byte == 0)
        .map_or(raw, |end| &raw[..end])
}

fn ustar_name(header: &[u8; BLOCK]) -> Vec<u8> {
    let name = field(&header[..100]);
    let prefix = field(&header[345..500]);
    if &header[257..262] == b"ustar" && !prefix.is_empty() {
        let mut full = prefix.to_vec();
        full.push(b'/');
        full.extend_from_slice(name);
        full
    } else {
        name.to_vec()
    }
}

/// A `KEY=VALUE` record of an extended header.
type PaxRecord<'a> = (&'a [u8], &'a [u8]);

/// The `LENGTH KEY=VALUE\n` records of an extended header.
fn pax_records(mut data: &[u8]) -> Result<Vec<PaxRecord<'_>>, Unpack> {
    let corrupt = || refused("The source archive has a corrupt extended header");
    let mut records = Vec::new();
    while !data.is_empty() {
        let space = data
            .iter()
            .position(|&byte| byte == b' ')
            .ok_or_else(corrupt)?;
        let length: usize = std::str::from_utf8(&data[..space])
            .ok()
            .and_then(|length| length.parse().ok())
            .filter(|&length| length > space + 1 && length <= data.len())
            .ok_or_else(corrupt)?;
        let record = &data[space + 1..length];
        let record = record.strip_suffix(b"\n").ok_or_else(corrupt)?;
        let equals = record
            .iter()
            .position(|&byte| byte == b'=')
            .ok_or_else(corrupt)?;
        records.push((&record[..equals], &record[equals + 1..]));
        data = &data[length..];
    }
    Ok(records)
}

fn read_padded(reader: &mut impl Read, size: u64) -> Result<Vec<u8>, Unpack> {
    let mut data = vec![0; usize::try_from(size).map_err(|_| refused("Oversized header"))?];
    reader.read_exact(&mut data)?;
    skip_padding(reader, size)?;
    Ok(data)
}

fn skip_padded(reader: &mut impl Read, size: u64) -> Result<(), Unpack> {
    let skipped = io::copy(&mut reader.take(size), &mut io::sink())?;
    if skipped != size {
        return Err(refused("The source archive is truncated"));
    }
    skip_padding(reader, size)
}

fn skip_padding(reader: &mut impl Read, size: u64) -> Result<(), Unpack> {
    let padding = (BLOCK as u64 - size % BLOCK as u64) % BLOCK as u64;
    let skipped = io::copy(&mut reader.take(padding), &mut io::sink())?;
    if skipped != padding {
        return Err(refused("The source archive is truncated"));
    }
    Ok(())
}

/// The entry name as a path relative to the root, made only of normal parts.
fn relative_path(name: &[u8]) -> Result<PathBuf, Unpack> {
    let path = Path::new(OsStr::from_bytes(name));
    let mut relative = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Normal(part) => relative.push(part),
            Component::CurDir => {}
            Component::RootDir | Component::ParentDir | Component::Prefix(_) => {
                return Err(refused(format!(
                    "The source archive holds an unsafe path {}",
                    path.display()
                )));
            }
        }
    }
    if relative.as_os_str().is_empty() {
        return Err(refused("The source archive holds an empty path"));
    }
    Ok(relative)
}

/// Creates the missing parents of `relative` and refuses to go through a
/// symbolic link or a file.
fn create_parents(root: &Path, relative: &Path) -> Result<(), Unpack> {
    let Some(parent) = relative.parent() else {
        return Ok(());
    };
    let mut current = root.to_path_buf();
    let mut walked = PathBuf::new();
    for part in parent.components() {
        current.push(part);
        walked.push(part);
        create_directory(&current, &walked)?;
    }
    Ok(())
}

fn create_directory(path: &Path, relative: &Path) -> Result<(), Unpack> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(refused(format!(
            "The source archive writes through {}, which is not a directory",
            relative.display()
        ))),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            fs::DirBuilder::new().mode(0o755).create(path)?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

/// Whether `target`, read from the directory of the link `link`, stays inside
/// the root without following any other link.
fn lexically_inside(link: &Path, target: &Path) -> bool {
    if target.as_os_str().is_empty() || target.is_absolute() {
        return false;
    }
    let mut depth: usize = link.components().count().saturating_sub(1);
    for part in target.components() {
        match part {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir => {
                let Some(up) = depth.checked_sub(1) else {
                    return false;
                };
                depth = up;
            }
            Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    true
}

/// Once every entry exists, links that chain through other links must still
/// resolve inside the root. A link to a missing file stays, as nothing can
/// follow it.
fn check_links(root: &Path, links: &[PathBuf]) -> Result<(), String> {
    let root = root
        .canonicalize()
        .map_err(|error| format!("Failed to check the source directory: {error}"))?;
    for link in links {
        match root.join(link).canonicalize() {
            Ok(resolved) if !resolved.starts_with(&root) => {
                return Err(format!(
                    "The link {} points outside the repository",
                    link.display()
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "The link {} cannot be resolved: {error}",
                    link.display()
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    /// A tar archive with one entry, without the end blocks.
    fn entry(name: &str, kind: u8, link: &str, data: &[u8]) -> Vec<u8> {
        let mut header = [0u8; BLOCK];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[100..107].copy_from_slice(b"0000644");
        header[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
        header[156] = kind;
        header[157..157 + link.len()].copy_from_slice(link.as_bytes());
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        header[148..156].copy_from_slice(b"        ");
        let sum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
        header[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        let mut bytes = header.to_vec();
        bytes.extend_from_slice(data);
        bytes.resize(bytes.len().div_ceil(BLOCK) * BLOCK, 0);
        bytes
    }

    fn extract_entries(entries: &[Vec<u8>]) -> (tempfile::TempDir, Result<(), String>) {
        let directory = tempfile::tempdir().expect("directory");
        let mut archive = entries.concat();
        archive.extend_from_slice(&[0; BLOCK * 2]);
        let path = directory.path().join("source.tar");
        fs::write(&path, archive).expect("archive");
        let result = extract(&path, &directory.path().join("source"));
        (directory, result)
    }

    #[test]
    fn regular_entries_unpack_with_their_mode() -> anyhow::Result<()> {
        let (directory, result) = extract_entries(&[
            entry("app/", b'5', "", b""),
            entry("app/Dockerfile", b'0', "", b"FROM scratch\n"),
            entry("app/link", b'2', "Dockerfile", b""),
            entry("deep/nested/file", b'0', "", b"x"),
        ]);
        result.map_err(anyhow::Error::msg)?;
        let root = directory.path().join("source");
        assert_eq!(
            fs::read_to_string(root.join("app/Dockerfile"))?,
            "FROM scratch\n"
        );
        assert_eq!(
            fs::read_link(root.join("app/link"))?,
            Path::new("Dockerfile")
        );
        assert_eq!(fs::read(root.join("deep/nested/file"))?, b"x");
        let mode = fs::metadata(root.join("app/Dockerfile"))?
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o644);
        Ok(())
    }

    #[test]
    fn unsafe_entries_are_refused() {
        for (entries, message) in [
            (
                vec![entry("/etc/passwd", b'0', "", b"x")],
                "unsafe path /etc/passwd",
            ),
            (
                vec![entry("a/../../escape", b'0', "", b"x")],
                "unsafe path a/../../escape",
            ),
            (
                vec![entry("out", b'2', "../outside", b"")],
                "The link out points outside the repository",
            ),
            (
                vec![entry("abs", b'2', "/etc", b"")],
                "The link abs points outside the repository",
            ),
            (
                vec![
                    entry("dir", b'2', "sub", b""),
                    entry("sub/", b'5', "", b""),
                    entry("dir/file", b'0', "", b"x"),
                ],
                "writes through dir, which is not a directory",
            ),
            (
                vec![entry("hard", b'1', "Dockerfile", b"")],
                "unsupported entry hard",
            ),
            (
                // Each link stays inside alone; chained they leave the root.
                vec![
                    entry("here", b'2', ".", b""),
                    entry("up", b'2', "here/..", b""),
                ],
                "The link up points outside the repository",
            ),
        ] {
            let (_directory, result) = extract_entries(&entries);
            let error = result.expect_err(message);
            assert!(error.contains(message), "{error} should contain {message}");
        }
    }

    #[test]
    fn nothing_is_written_outside_the_root() {
        let (directory, result) = extract_entries(&[
            entry("x", b'2', ".", b""),
            entry("x/../../outside-file", b'0', "", b"x"),
        ]);
        assert!(result.is_err());
        assert!(!directory.path().join("outside-file").exists());
    }

    #[tokio::test]
    async fn git_archive_round_trips_long_paths_and_links() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let work = directory.path().join("work");
        let long = format!("{}/Dockerfile", "a".repeat(120));
        fs::create_dir_all(work.join(Path::new(&long).parent().unwrap_or(Path::new("."))))?;
        fs::write(work.join(&long), "FROM scratch\n")?;
        std::os::unix::fs::symlink(&long, work.join("Dockerfile"))?;
        let git = |arguments: &[&str]| {
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.test"])
                .args(arguments)
                .current_dir(&work)
                .output()
        };
        assert!(git(&["init", "-q", "-b", "main"])?.status.success());
        assert!(git(&["add", "."])?.status.success());
        assert!(git(&["commit", "-q", "-m", "init"])?.status.success());
        let commit = String::from_utf8(git(&["rev-parse", "HEAD"])?.stdout)?;
        let archive_path = directory.path().join("source.tar");
        archive(
            &work.join(".git"),
            commit.trim(),
            &archive_path,
            MIB,
            Duration::from_secs(10),
        )
        .await
        .map_err(anyhow::Error::msg)?;
        let root = directory.path().join("source");
        extract(&archive_path, &root).map_err(anyhow::Error::msg)?;
        assert_eq!(fs::read_to_string(root.join(&long))?, "FROM scratch\n");
        assert_eq!(
            fs::read_to_string(root.join("Dockerfile"))?,
            "FROM scratch\n"
        );
        Ok(())
    }

    #[test]
    fn entry_count_is_capped() {
        let entries: Vec<Vec<u8>> = (0..4)
            .map(|index| entry(&format!("file-{index}"), b'0', "", b""))
            .collect();
        let mut archive = entries.concat();
        archive.extend_from_slice(&[0; BLOCK * 2]);
        let directory = tempfile::tempdir().expect("directory");
        let unpack_with = |cap| {
            let root = directory.path().join(format!("source-{cap}"));
            fs::create_dir(&root).expect("root");
            unpack(&mut archive.as_slice(), &root, &mut Vec::new(), cap)
        };
        assert!(unpack_with(4).is_ok());
        match unpack_with(3) {
            Err(Unpack::Refused(message)) => {
                assert_eq!(message, "The source archive holds more than 3 entries");
            }
            _ => panic!("a fourth entry must be refused"),
        }
        assert_eq!(MAX_ENTRIES, 200_000);
    }

    #[tokio::test]
    async fn oversized_archive_stops_at_the_limit() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let work = directory.path().join("work");
        fs::create_dir_all(&work)?;
        let mut blob = vec![0; 3 * MIB as usize];
        getrandom::fill(&mut blob)?;
        fs::write(work.join("blob.bin"), blob)?;
        let git = |arguments: &[&str]| {
            Command::new("git")
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.test"])
                .args(arguments)
                .current_dir(&work)
                .output()
        };
        assert!(git(&["init", "-q", "-b", "main"])?.status.success());
        assert!(git(&["add", "."])?.status.success());
        assert!(git(&["commit", "-q", "-m", "init"])?.status.success());
        let commit = String::from_utf8(git(&["rev-parse", "HEAD"])?.stdout)?;
        let archive_path = directory.path().join("source.tar");
        let Err(error) = archive(
            &work.join(".git"),
            commit.trim(),
            &archive_path,
            MIB,
            Duration::from_secs(10),
        )
        .await
        else {
            anyhow::bail!("a 3 MiB archive must exceed a 1 MiB limit");
        };
        // Reading stopped right after the limit, not at the end of the
        // 3 MiB archive.
        assert_eq!(
            error,
            "Source archive is at least 2 MiB, over the 1 MiB limit"
        );
        assert!(fs::metadata(&archive_path)?.len() <= MIB);
        Ok(())
    }
}
