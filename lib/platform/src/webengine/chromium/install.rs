//! Chrome for Testing, downloaded only on first use. Google's Mac archives
//! have no vendor signature (linker ad hoc on arm64, unsigned on x64). Pin
//! both the archive before extraction and the whole installed tree, including
//! the helpers, framework links and Info.plist (com.google.chrome.for.testing).

use std::{
	fs::{self, File},
	io::{self, Read, Write},
	os::unix::fs::MetadataExt as _,
	path::{Path, PathBuf},
	process::{Command, Output, Stdio},
};

use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use stencil_encoding::hex;
use stencil_os::{fs::open_no_follow, user};

use crate::WebSetup;

const VERSION: &str = "159.0.8154.112";
const BUCKET: &str = "https://storage.googleapis.com/chrome-for-testing-public";
const EXECUTABLE: &str = "Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing";

struct Release {
	platform: &'static str,
	bytes:    u64,
	archive:  &'static [u8; 64],
	tree:     &'static [u8; 64],
}

#[cfg(target_arch = "aarch64")]
const RELEASE: Release = Release {
	platform: "mac-arm64",
	bytes:    201_509_367,
	archive:  b"5e17989f49537c43cc79c976d395f59fdae24d3e5c819922fd7ead662d9ad743",
	tree:     b"8b41a7e73d5401cf416c85f875ba440ea8f0ee835d39b6269b77e47540665db4",
};

#[cfg(target_arch = "x86_64")]
const RELEASE: Release = Release {
	platform: "mac-x64",
	bytes:    213_195_981,
	archive:  b"01d22a50096e9d46979845ec0b71ae54c2bc13334a474575ef7c7bd3f6c3a2dd",
	tree:     b"46bd3b65ce585057ecb7ea5260416293224e6a08d139188af6ef9b122d1d8af4",
};

/// The verified browser executable. Blocks the calling worker, never the UI.
/// Keep successful verification for this process, not a failed attempt or a
/// path since evicted by the system.
pub(super) fn ensure() -> Result<PathBuf, String> {
	static READY: Mutex<Option<PathBuf>> = Mutex::new(None);
	let mut ready = READY.lock();
	if let Some(path) = ready.as_ref()
		&& path.symlink_metadata().is_ok_and(|meta| meta.is_file())
	{
		return Ok(path.clone());
	}
	*ready = None;
	super::setup(Some(WebSetup::PreparingChromium));
	let result = install();
	super::setup(None);
	let path = result.map_err(|e| format!("Chrome for Testing {VERSION}: {e}"))?;
	*ready = Some(path.clone());
	Ok(path)
}

fn install() -> io::Result<PathBuf> {
	let root = user::Env::current()
		.cache_dir(&crate::app_identity().id)
		.filter(|path| path.is_absolute())
		.ok_or_else(|| io::Error::other("no user cache directory"))?
		.join("Chromium");
	install_in(&root)
}

pub(super) fn install_in(cache: &Path) -> io::Result<PathBuf> {
	let root = cache.join(VERSION);
	stencil_os::fs::private_dirs()
		.recursive(true)
		.create(&root)?;
	let meta = root.symlink_metadata()?;
	if !meta.is_dir() || meta.uid() != user::uid() || meta.mode() & 0o077 != 0 {
		return Err(io::Error::other(format!("{} is not a private directory", root.display())));
	}

	// Lock across processes before checking, so a second first launch waits
	// for the first download instead of starting its own.
	let lock = open_no_follow(
		&root.join(".lock"),
		stencil_os::fs::private_files()
			.create(true)
			.truncate(false)
			.write(true),
	)?;
	lock.lock()?;
	let target = root.join(RELEASE.platform);
	let executable = target.join(EXECUTABLE);
	let replace = match target.symlink_metadata() {
		Ok(meta) if meta.is_dir() && verified(&target)? => return Ok(executable),
		Ok(_) => true,
		Err(e) if e.kind() == io::ErrorKind::NotFound => false,
		Err(e) => return Err(e),
	};

	let staging = tempfile::tempdir_in(&root)?;
	let incoming = download(staging.path())?;
	if !verified(&incoming)? {
		return Err(io::Error::other("extracted browser failed its SHA-256 check"));
	}
	if replace {
		fs::rename(&target, staging.path().join("invalid"))?;
	}
	fs::rename(incoming, target)?;
	Ok(executable)
}

fn download(dir: &Path) -> io::Result<PathBuf> {
	let platform = RELEASE.platform;
	let archive = dir.join("chrome.zip");
	let file = File::create_new(&archive)?;
	let mut curl = Command::new("/usr/bin/curl")
		.args(["-q", "--fail", "--silent", "--show-error", "--proto", "=https", "--tlsv1.2"])
		.args(["--connect-timeout", "20", "--max-time", "600", "--max-filesize"])
		.arg(RELEASE.bytes.to_string())
		.arg(format!("{BUCKET}/{VERSION}/{platform}/chrome-{platform}.zip"))
		.stdout(Stdio::piped())
		.stderr(Stdio::piped())
		.spawn()?;
	let hash = receive(curl.stdout.take().expect("piped"), file, RELEASE.bytes, |percent| {
		super::setup(Some(WebSetup::DownloadingChromium(percent)));
	});
	let output = curl.wait_with_output()?;
	let digest = hash?;
	check("curl", output)?;
	if hex::decode_array::<32>(RELEASE.archive) != Some(digest) {
		return Err(io::Error::other("download failed its SHA-256 check"));
	}
	super::setup(Some(WebSetup::PreparingChromium));
	check(
		"ditto",
		Command::new("/usr/bin/ditto")
			.args(["-x", "-k"])
			.arg(archive)
			.arg(dir)
			.output()?,
	)?;
	Ok(dir.join(format!("chrome-{platform}")))
}

/// Hash the stream as we save it. Only whole percentage changes cross to
/// the main thread; a completed transfer still needs verification.
fn receive(
	mut source: impl Read,
	mut file: impl Write,
	total: u64,
	mut progress: impl FnMut(u8),
) -> io::Result<[u8; 32]> {
	let mut hash = Sha256::new();
	let mut buffer = [0; 16 * 1024];
	let mut received = 0;
	let mut last = 0;
	progress(0);
	loop {
		let n = source.read(&mut buffer)?;
		if n == 0 {
			return Ok(hash.finalize().into());
		}
		received += n as u64;
		if received > total {
			return Err(io::Error::other("browser archive exceeds expected size"));
		}
		file.write_all(&buffer[..n])?;
		hash.update(&buffer[..n]);
		let percent = (100 * received / total) as u8;
		if percent != last && percent < 100 {
			progress(percent);
			last = percent;
		}
	}
}

fn check(program: &str, output: Output) -> io::Result<()> {
	if output.status.success() {
		return Ok(());
	}
	Err(io::Error::other(format!(
		"{program} ({}): {}",
		output.status,
		String::from_utf8_lossy(&output.stderr).trim()
	)))
}

#[test]
fn archive_progress_tracks_saved_bytes_and_stops_at_the_size_limit() {
	let data = [42; 1000];
	let chunks = data[..470].chain(&data[470..471]).chain(&data[471..]);
	let mut saved = Vec::new();
	let mut updates = Vec::new();
	let digest = receive(chunks, &mut saved, data.len() as u64, |p| updates.push(p)).unwrap();
	assert_eq!(digest, <[u8; 32]>::from(Sha256::digest(data)));
	assert_eq!(saved, data);
	assert_eq!(updates, [0, 47]);
	assert!(receive(&data[..], io::sink(), 16, |_| {}).is_err());
}

fn verified(dir: &Path) -> io::Result<bool> {
	let mut hash = Sha256::new();
	hash_dir(dir, &mut hash)?;
	Ok(hex::decode_array::<32>(RELEASE.tree) == Some(hash.finalize().into()))
}

/// Hash the contents of `chrome-mac-*` in byte-sorted sibling order. Names
/// and link targets are NUL-terminated, an empty name ends each directory.
/// Never follow links when checking the cache.
fn hash_dir(dir: &Path, hash: &mut Sha256) -> io::Result<()> {
	let mut names = fs::read_dir(dir)?
		.map(|entry| entry.map(|entry| entry.file_name()))
		.collect::<io::Result<Vec<_>>>()?;
	names.sort_unstable();
	for name in names {
		hash.update(name.as_encoded_bytes());
		hash.update([0]);
		let path = dir.join(name);
		let meta = path.symlink_metadata()?;
		if meta.is_dir() {
			hash.update(b"d");
			hash_dir(&path, hash)?;
		} else if meta.is_symlink() {
			hash.update(b"l");
			hash.update(path.read_link()?.as_os_str().as_encoded_bytes());
			hash.update([0]);
		} else if meta.is_file() {
			hash.update(if meta.mode() & 0o100 != 0 { b"x" } else { b"f" });
			hash.update(meta.len().to_le_bytes());
			hash_file(&path, hash)?;
		} else {
			return Err(io::Error::other("unexpected file type in browser cache"));
		}
	}
	hash.update([0]);
	Ok(())
}

fn hash_file(path: &Path, hash: &mut Sha256) -> io::Result<()> {
	let mut file = open_no_follow(path, File::options().read(true))?;
	let mut buffer = [0; 8192];
	loop {
		let n = file.read(&mut buffer)?;
		if n == 0 {
			return Ok(());
		}
		hash.update(&buffer[..n]);
	}
}
