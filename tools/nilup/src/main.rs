// tools/nilup/src/main.rs — Onuron OS OTA System Update & Root Key Authority CLI

use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use nilpkg::{generate_keypair, hex};
use nilupd::{
    capture_source_xattrs, sign_payload, sign_update, validate_payload, verify_any,
    PayloadDirectory, PayloadFile, PayloadManifest, UpdateManifest, PAYLOAD_FORMAT,
    PAYLOAD_FORMAT_VERSION,
};
use sha2::{Digest, Sha256};

fn print_help() {
    println!("=========================================================");
    println!("     Onuron OS Release Authority & Update Tool (nilup)    ");
    println!("=========================================================");
    println!("Usage:");
    println!("  nilup keygen <out_key_path>");
    println!("        Generate an Ed25519 signing keypair for OS releases.");
    println!("  nilup sign <image_path> <out_update_dir> --key <key_file>");
    println!("             [--name <name>] [--version <ver>] [--target-slot <A|B>]");
    println!("             [--current-hash <sha256>]");
    println!("        Sign an OS system image and produce a verified A/B update directory.");
    println!("  nilup verify <update_dir> --key-dir <trusted_key_dir>");
    println!(
        "        Verify an update directory (image + update.json, or payload.json + files/) against trusted publisher keys."
    );
    println!("  nilup verify-boot <boot-manifest.json> <boot-manifest.sig>");
    println!("        Verify an embedded boot manifest's Ed25519 signature (key from inside the signed manifest).");
    println!("  nilup payload-pack <source_dir> <out_dir> --key <key_file>");
    println!("             [--name <name>] [--version <ver>] [--target-slot <A|B>]");
    println!("             [--current-hash <sha256>] [--device <id>] [--rollback-index <n>]");
    println!("        Pack a directory into a signed multi-file payload (payload.json + files/).");
    println!("        Format v3 records every directory's mode/owner and user.* xattrs, plus");
    println!("        security.capability / system.posix_acl_* when the packer can read them.");
    println!("  nilup info <update_dir_or_json>");
    println!("        Display parsed update manifest information.");
    println!("=========================================================");
}

fn file_sha256(path: &Path) -> Result<String, String> {
    let mut file =
        fs::File::open(path).map_err(|e| format!("Could not open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Read error: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn cmd_keygen(args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return Err("Usage: nilup keygen <out_key_path>".into());
    }
    let key_path = Path::new(&args[0]);
    let pub_path = key_path.with_extension("pub");

    let (signing_key, verifying_key) = generate_keypair();
    let priv_hex = hex::encode(signing_key.to_bytes());
    let pub_hex = hex::encode(verifying_key.to_bytes());

    if let Some(parent) = key_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create directory {}: {e}", parent.display()))?;
    }

    fs::write(key_path, format!("{}\n", priv_hex))
        .map_err(|e| format!("Could not write private key to {}: {e}", key_path.display()))?;
    fs::write(&pub_path, format!("{}\n", pub_hex))
        .map_err(|e| format!("Could not write public key to {}: {e}", pub_path.display()))?;

    println!("[nilup] Successfully generated release keypair:");
    println!("  Private key: {}", key_path.display());
    println!("  Public key:  {}", pub_path.display());
    println!("  Public Key Hex: {}", pub_hex);
    Ok(())
}

fn cmd_sign(args: &[String]) -> Result<(), String> {
    if args.len() < 2 {
        return Err("Usage: nilup sign <image_path> <out_update_dir> --key <key_file> [--name <name>] [--version <ver>] [--target-slot <slot>] [--current-hash <hash>]".into());
    }
    let image_path = PathBuf::from(&args[0]);
    let update_dir = PathBuf::from(&args[1]);

    let mut key_file: Option<PathBuf> = None;
    let mut name = "OnuronOS System Update".to_string();
    let mut version = "1.0.0".to_string();
    let mut target_slot = "B".to_string();
    let mut current_hash = String::new();
    let mut target_device = String::new();
    let mut rollback_index: u32 = 0;

    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--key" => {
                i += 1;
                key_file = args.get(i).map(PathBuf::from);
            }
            "--name" => {
                i += 1;
                if let Some(n) = args.get(i) {
                    name = n.clone();
                }
            }
            "--version" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    version = v.clone();
                }
            }
            "--target-slot" => {
                i += 1;
                if let Some(s) = args.get(i) {
                    target_slot = s.to_uppercase();
                }
            }
            "--current-hash" => {
                i += 1;
                if let Some(h) = args.get(i) {
                    current_hash = h.clone();
                }
            }
            "--device" => {
                i += 1;
                if let Some(d) = args.get(i) {
                    target_device = d.clone();
                }
            }
            "--rollback-index" => {
                i += 1;
                if let Some(r) = args.get(i) {
                    rollback_index = r
                        .parse::<u32>()
                        .map_err(|e| format!("Invalid rollback index: {e}"))?;
                }
            }
            other => return Err(format!("Unknown option '{other}'")),
        }
        i += 1;
    }

    let key_path = key_file.ok_or("Missing required --key option")?;
    let key_text = fs::read_to_string(&key_path)
        .map_err(|e| format!("Could not read key {}: {e}", key_path.display()))?;
    let raw_key =
        hex::decode(key_text.trim()).map_err(|e| format!("Invalid hex private key: {e}"))?;
    let key_bytes: [u8; 32] = raw_key
        .try_into()
        .map_err(|_| "Private key must be exactly 32 bytes (64 hex characters)")?;
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&key_bytes);

    if !image_path.is_file() {
        return Err(format!(
            "Image file does not exist: {}",
            image_path.display()
        ));
    }

    fs::create_dir_all(&update_dir).map_err(|e| {
        format!(
            "Could not create update directory {}: {e}",
            update_dir.display()
        )
    })?;

    let dest_image = update_dir.join("image");
    if image_path != dest_image {
        fs::copy(&image_path, &dest_image)
            .map_err(|e| format!("Could not copy image to {}: {e}", dest_image.display()))?;
    }

    let meta = fs::metadata(&dest_image).map_err(|e| format!("Could not stat image: {e}"))?;
    let image_size = meta.len();

    println!(
        "[nilup] Computing SHA-256 for {} ({} bytes)...",
        dest_image.display(),
        image_size
    );
    let image_sha256 = file_sha256(&dest_image)?;

    // Boot-digest binding (ADR-0046 slice 2b): when the image is a
    // gzip'd newc initramfs, sign its boot content digest so the
    // device binds the slot to the tree nilinit will verify.
    // Opaque (non-cpio) images stay unbound — loudly, not silently.
    let boot_digest = match std::fs::read(&dest_image)
        .ok()
        .and_then(|b| nilupd::payload::boot_digest_of_cpio_gz(&b).ok())
    {
        Some(d) => Some(d),
        None => {
            eprintln!(
                "[nilup] WARNING: image is not a readable cpio.gz initramfs; boot digest binding skipped"
            );
            None
        }
    };

    let mut manifest = UpdateManifest {
        name,
        version,
        target_slot,
        current_image_sha256: current_hash,
        image_sha256,
        image_size,
        target_device,
        rollback_index,
        signature_hex: None,
        public_key_hex: None,
        boot_content_digest: boot_digest,
    };

    sign_update(&mut manifest, &signing_key);

    let manifest_path = update_dir.join("update.json");
    let json_text = serde_json::to_string_pretty(&manifest)
        .map_err(|e| format!("Failed to serialize manifest: {e}"))?;
    fs::write(&manifest_path, json_text).map_err(|e| {
        format!(
            "Could not write manifest to {}: {e}",
            manifest_path.display()
        )
    })?;

    println!(
        "[nilup] Successfully packaged and signed update directory -> {}",
        update_dir.display()
    );
    if let Some(sig) = &manifest.signature_hex {
        println!("  Signature:  {}", sig);
    }
    if let Some(pubk) = &manifest.public_key_hex {
        println!("  Publisher:  {}", pubk);
    }
    Ok(())
}

fn cmd_payload_pack(args: &[String]) -> Result<(), String> {
    if args.len() < 2 {
        return Err("Usage: nilup payload-pack <source-dir> <out-dir> --key <key_file> [--name <name>] [--version <ver>] [--target-slot <A|B>] [--current-hash <hash>] [--device <id>] [--rollback-index <n>]".into());
    }
    let source_dir = PathBuf::from(&args[0]);
    let out_dir = PathBuf::from(&args[1]);
    if !source_dir.is_dir() {
        return Err(format!(
            "Source directory does not exist: {}",
            source_dir.display()
        ));
    }

    let mut key_file: Option<PathBuf> = None;
    let mut name = "OnuronOS System Update".to_string();
    let mut version = "1.0.0".to_string();
    let mut target_slot = "B".to_string();
    let mut current_hash = String::new();
    let mut target_device = String::new();
    let mut rollback_index: u32 = 0;

    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--key" => {
                i += 1;
                key_file = args.get(i).map(PathBuf::from);
            }
            "--name" => {
                i += 1;
                if let Some(n) = args.get(i) {
                    name = n.clone();
                }
            }
            "--version" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    version = v.clone();
                }
            }
            "--target-slot" => {
                i += 1;
                if let Some(s) = args.get(i) {
                    target_slot = s.to_uppercase();
                }
            }
            "--current-hash" => {
                i += 1;
                if let Some(h) = args.get(i) {
                    current_hash = h.clone();
                }
            }
            "--device" => {
                i += 1;
                if let Some(d) = args.get(i) {
                    target_device = d.clone();
                }
            }
            "--rollback-index" => {
                i += 1;
                if let Some(r) = args.get(i) {
                    rollback_index = r
                        .parse::<u32>()
                        .map_err(|e| format!("Invalid rollback index: {e}"))?;
                }
            }
            other => return Err(format!("Unknown option '{other}'")),
        }
        i += 1;
    }

    let key_path = key_file.ok_or("Missing required --key option")?;
    let key_text = fs::read_to_string(&key_path)
        .map_err(|e| format!("Could not read key {}: {e}", key_path.display()))?;
    let raw_key =
        hex::decode(key_text.trim()).map_err(|e| format!("Invalid hex private key: {e}"))?;
    let key_bytes: [u8; 32] = raw_key
        .try_into()
        .map_err(|_| "Private key must be exactly 32 bytes (64 hex characters)")?;
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&key_bytes);

    let files_root = out_dir.join("files");
    if out_dir.exists() {
        // A stale payload tree would ship old files the manifest no longer lists.
        fs::remove_dir_all(&out_dir)
            .map_err(|e| format!("Could not clear old payload dir {}: {e}", out_dir.display()))?;
    }
    fs::create_dir_all(&files_root)
        .map_err(|e| format!("Could not create {}: {e}", files_root.display()))?;

    let mut entries = Vec::new();
    let mut directories = Vec::new();
    collect_payload_entries(&source_dir, &source_dir, &mut entries, &mut directories)?;
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    directories.sort_by(|a, b| a.path.cmp(&b.path));

    let mut files = Vec::with_capacity(entries.len());
    for (rel, src, mode) in &entries {
        let dest = files_root.join(rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
        }
        fs::copy(src, &dest).map_err(|e| {
            format!(
                "Could not copy {} -> {}: {e}",
                src.display(),
                dest.display()
            )
        })?;
        let sha256 = file_sha256(&dest)?;
        let size = fs::metadata(&dest)
            .map_err(|e| format!("Could not stat {}: {e}", dest.display()))?
            .len();
        files.push(PayloadFile {
            path: rel.clone(),
            size,
            sha256,
            mode: *mode,
            uid: file_owner(src).0,
            gid: file_owner(src).1,
            xattrs: capture_source_xattrs(src)?,
        });
    }

    // Boot-digest binding (ADR-0046 slice 2): sign the digest of the
    // tree as packed, so the device verifies the staged tree against
    // the signature itself, not only against slot metadata.
    let boot_digest = nilupd::payload::boot_content_digest(&files_root)?;

    let mut manifest = PayloadManifest {
        format: PAYLOAD_FORMAT.to_string(),
        format_version: PAYLOAD_FORMAT_VERSION,
        name,
        version,
        target_slot,
        current_image_sha256: current_hash,
        target_device,
        rollback_index,
        files,
        directories,
        signature_hex: None,
        public_key_hex: None,
        boot_content_digest: Some(boot_digest),
    };
    // Refuse to sign a payload that could not be applied: an inconsistent
    // xattr, a missing directory entry or an unsafe mode would be rejected on
    // the device, and a signed-but-invalid release is worse than a pack error.
    validate_payload(&manifest)?;
    sign_payload(&mut manifest, &signing_key);

    let manifest_path = out_dir.join("payload.json");
    let json_text = serde_json::to_string_pretty(&manifest)
        .map_err(|e| format!("Failed to serialize payload manifest: {e}"))?;
    fs::write(&manifest_path, json_text).map_err(|e| {
        format!(
            "Could not write manifest to {}: {e}",
            manifest_path.display()
        )
    })?;

    println!(
        "[nilup] Packaged {} file(s) and {} directories into {}",
        manifest.files.len(),
        manifest.directories.len(),
        out_dir.display()
    );
    if let Some(sig) = &manifest.signature_hex {
        println!("  Signature:  {sig}");
    }
    if let Some(pubk) = &manifest.public_key_hex {
        println!("  Publisher:  {pubk}");
    }
    Ok(())
}

fn collect_payload_entries(
    root: &Path,
    dir: &Path,
    files: &mut Vec<(String, PathBuf, u32)>,
    directories: &mut Vec<PayloadDirectory>,
) -> Result<(), String> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| format!("Could not read {}: {e}", dir.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Could not read {}: {e}", dir.display()))?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| format!("Could not stat {}: {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "Payload source contains a symlink (not supported): {}",
                path.display()
            ));
        }
        let rel = path
            .strip_prefix(root)
            .map_err(|e| format!("Path {} is outside {}: {e}", path.display(), root.display()))?
            .to_string_lossy()
            .replace('\\', "/");
        if meta.is_dir() {
            let (uid, gid) = file_owner(&path);
            directories.push(PayloadDirectory {
                path: rel,
                mode: file_mode(&meta),
                uid,
                gid,
                xattrs: capture_source_xattrs(&path)?,
            });
            collect_payload_entries(root, &path, files, directories)?;
        } else if meta.is_file() {
            let mode = file_mode(&meta);
            files.push((rel, path, mode));
        } else {
            return Err(format!(
                "Payload source contains a non-regular file: {}",
                path.display()
            ));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn file_mode(meta: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o777
}

#[cfg(not(unix))]
fn file_mode(meta: &fs::Metadata) -> u32 {
    if meta.is_dir() {
        // v3 validation requires owner read+search on every directory; the
        // Windows packer has no real modes, so report the conventional ones.
        0o755
    } else {
        0o644
    }
}

#[cfg(unix)]
fn file_owner(path: &Path) -> (u32, u32) {
    use std::os::unix::fs::MetadataExt;
    match fs::metadata(path) {
        Ok(meta) => (meta.uid(), meta.gid()),
        Err(_) => (0, 0),
    }
}

#[cfg(not(unix))]
fn file_owner(_path: &Path) -> (u32, u32) {
    (0, 0)
}

fn cmd_verify(args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return Err("Usage: nilup verify <update_dir> --key-dir <trusted_key_dir>".into());
    }
    let update_dir = PathBuf::from(&args[0]);

    let mut key_dir: Option<PathBuf> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--key-dir" => {
                i += 1;
                key_dir = args.get(i).map(PathBuf::from);
            }
            other => return Err(format!("Unknown option '{other}'")),
        }
        i += 1;
    }

    let key_dir = key_dir.ok_or("Missing required --key-dir option")?;
    // `verify_any` auto-detects the layout: one signed image (`update.json` +
    // `image`) or a multi-file payload (`payload.json` + `files/`). Both use
    // the same Ed25519 envelope and the same explicit trust store.
    let verified = verify_any(&update_dir, &key_dir)?;
    let digest = verified.digest()?;

    println!("[nilup] Verification SUCCESSFUL:");
    println!("  Directory: {}", update_dir.display());
    println!("  Format:    {}", verified.format().as_str());
    println!("  Version:   {}", verified.version());
    println!("  Target:    Slot {}", verified.target_slot());
    println!("  SHA-256:   {digest}");
    if let Some(pubk) = verified.public_key_hex() {
        println!("  Publisher: {pubk}");
    }
    Ok(())
}

fn cmd_info(args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return Err("Usage: nilup info <update_dir_or_json>".into());
    }
    let path = Path::new(&args[0]);
    let manifest_path = if path.is_dir() {
        path.join("update.json")
    } else {
        path.to_path_buf()
    };

    let text = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("Could not read manifest {}: {e}", manifest_path.display()))?;
    let manifest: UpdateManifest =
        serde_json::from_str(&text).map_err(|e| format!("Malformed manifest JSON: {e}"))?;

    println!("=========================================================");
    println!("Update Manifest: {}", manifest.name);
    println!("=========================================================");
    println!("Version:          {}", manifest.version);
    println!("Target Slot:      {}", manifest.target_slot);
    println!("Image Size:       {} bytes", manifest.image_size);
    println!("Image SHA-256:    {}", manifest.image_sha256);
    println!(
        "Base SHA-256:     {}",
        if manifest.current_image_sha256.is_empty() {
            "(unrestricted / full image)"
        } else {
            &manifest.current_image_sha256
        }
    );
    println!(
        "Publisher PubKey: {}",
        manifest.public_key_hex.as_deref().unwrap_or("none")
    );
    println!(
        "Signature:        {}",
        manifest.signature_hex.as_deref().unwrap_or("none")
    );
    println!("=========================================================");
    Ok(())
}

/// Verify a boot manifest's signature over its exact bytes, with the
/// publisher key taken from inside the signed manifest (mirrors
/// nilinit's boot-time check). Self-consistency only: the trust
/// anchor at boot is the bootloader-passed content digest.
fn verify_boot_files(manifest_path: &Path, sig_path: &Path) -> Result<(), String> {
    let manifest_bytes = fs::read(manifest_path).map_err(|e| {
        format!(
            "Could not read boot manifest {}: {e}",
            manifest_path.display()
        )
    })?;
    let manifest: serde_json::Value = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| format!("Boot manifest is not valid JSON: {e}"))?;
    let pubkey_hex = manifest
        .get("pubkey_hex")
        .and_then(|v| v.as_str())
        .ok_or("Boot manifest has no pubkey_hex field")?;
    let pubkey_bytes = hex::decode(pubkey_hex.trim())
        .map_err(|e| format!("Bad pubkey_hex in boot manifest: {e}"))?;
    let pubkey_arr: [u8; 32] = pubkey_bytes
        .as_slice()
        .try_into()
        .map_err(|_| "Boot manifest pubkey is not 32 bytes".to_string())?;
    let verifying_key = ed25519_dalek::VerifyingKey::from_bytes(&pubkey_arr)
        .map_err(|e| format!("Invalid boot manifest pubkey: {e}"))?;
    let sig_text = fs::read_to_string(sig_path)
        .map_err(|e| format!("Could not read boot signature {}: {e}", sig_path.display()))?;
    let sig_bytes =
        hex::decode(sig_text.trim()).map_err(|e| format!("Boot signature is not hex: {e}"))?;
    let sig_arr: [u8; 64] = sig_bytes
        .as_slice()
        .try_into()
        .map_err(|_| "Boot signature is not 64 bytes".to_string())?;
    let signature = ed25519_dalek::Signature::from_bytes(&sig_arr);
    verifying_key
        .verify_strict(&manifest_bytes, &signature)
        .map_err(|e| format!("Boot manifest signature verification failed: {e}"))
}

fn cmd_verify_boot(args: &[String]) -> Result<(), String> {
    if args.len() < 2 {
        return Err("Usage: nilup verify-boot <boot-manifest.json> <boot-manifest.sig>".into());
    }
    verify_boot_files(Path::new(&args[0]), Path::new(&args[1]))?;
    println!("[nilup] Boot manifest signature verified");
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 || args[1] == "help" || args[1] == "--help" {
        print_help();
        return ExitCode::SUCCESS;
    }

    let res = match args[1].as_str() {
        "keygen" => cmd_keygen(&args[2..]),
        "sign" => cmd_sign(&args[2..]),
        "payload-pack" => cmd_payload_pack(&args[2..]),
        "verify" => cmd_verify(&args[2..]),
        "verify-boot" => cmd_verify_boot(&args[2..]),
        "info" => cmd_info(&args[2..]),
        cmd => Err(format!(
            "Unknown command '{cmd}'. Run 'nilup --help' for usage."
        )),
    };

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("[ERROR] {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_keygen_sign_verify_roundtrip() {
        let temp = std::env::temp_dir().join(format!(
            "nilup-test-{:x}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let key_path = temp.join("release.key");
        let image_path = temp.join("source.img");
        let update_dir = temp.join("update_pkg");
        let key_dir = temp.join("keys");
        let trusted_dir = key_dir.join("trusted");

        fs::create_dir_all(&trusted_dir).unwrap();
        fs::write(&image_path, b"ONURON_OS_SYSTEM_IMAGE_PAYLOAD_V1").unwrap();

        // 1. Keygen
        cmd_keygen(&[key_path.to_string_lossy().to_string()]).unwrap();
        assert!(key_path.is_file());
        let pub_key_path = key_path.with_extension("pub");
        assert!(pub_key_path.is_file());

        // Copy pub key to trusted key dir
        let pub_hex = fs::read_to_string(&pub_key_path).unwrap();
        fs::write(trusted_dir.join("release.pub"), pub_hex.trim()).unwrap();

        // 2. Sign
        cmd_sign(&[
            image_path.to_string_lossy().to_string(),
            update_dir.to_string_lossy().to_string(),
            "--key".to_string(),
            key_path.to_string_lossy().to_string(),
            "--name".to_string(),
            "OnuronOS v1.1".to_string(),
            "--version".to_string(),
            "1.1.0".to_string(),
            "--target-slot".to_string(),
            "B".to_string(),
        ])
        .unwrap();
        assert!(update_dir.join("update.json").is_file());
        assert!(update_dir.join("image").is_file());

        // 3. Info
        cmd_info(&[update_dir.to_string_lossy().to_string()]).unwrap();

        // 4. Verify
        cmd_verify(&[
            update_dir.to_string_lossy().to_string(),
            "--key-dir".to_string(),
            key_dir.to_string_lossy().to_string(),
        ])
        .unwrap();

        // 5. Tampered image fails verify
        fs::write(update_dir.join("image"), b"TAMPERED_PAYLOAD").unwrap();
        let res = cmd_verify(&[
            update_dir.to_string_lossy().to_string(),
            "--key-dir".to_string(),
            key_dir.to_string_lossy().to_string(),
        ]);
        assert!(
            res.is_err(),
            "Verification must fail on tampered image payload"
        );

        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn test_verify_boot_accepts_valid_and_rejects_tampering() {
        use ed25519_dalek::Signer as _;

        let temp = std::env::temp_dir().join(format!(
            "nilup-verify-boot-{:x}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&temp).unwrap();
        let manifest_path = temp.join("boot-manifest.json");
        let sig_path = temp.join("boot-manifest.sig");

        let (signer, verifying) = generate_keypair();
        let manifest = serde_json::json!({
            "format": 1,
            "signer": "test",
            "arch": "x86_64",
            "pubkey_hex": hex::encode(verifying.to_bytes()),
            "kernel_sha256": "",
            "cmdline_sha256": "",
            "content_sha256": "a".repeat(64),
        });
        let bytes = serde_json::to_vec(&manifest).unwrap();
        fs::write(&manifest_path, &bytes).unwrap();
        fs::write(
            &sig_path,
            format!("{}\n", hex::encode(signer.sign(&bytes).to_bytes())),
        )
        .unwrap();
        cmd_verify_boot(&[
            manifest_path.to_string_lossy().to_string(),
            sig_path.to_string_lossy().to_string(),
        ])
        .unwrap();

        // Tampered manifest bytes no longer match the signature.
        let mut tampered = bytes.clone();
        tampered[10] ^= 1;
        fs::write(&manifest_path, &tampered).unwrap();
        assert!(
            cmd_verify_boot(&[
                manifest_path.to_string_lossy().to_string(),
                sig_path.to_string_lossy().to_string(),
            ])
            .is_err(),
            "tampered boot manifest must fail verification"
        );

        // A signature from a different key over the pristine bytes fails too.
        fs::write(&manifest_path, &bytes).unwrap();
        let (other, _) = generate_keypair();
        fs::write(
            &sig_path,
            format!("{}\n", hex::encode(other.sign(&bytes).to_bytes())),
        )
        .unwrap();
        assert!(
            cmd_verify_boot(&[
                manifest_path.to_string_lossy().to_string(),
                sig_path.to_string_lossy().to_string(),
            ])
            .is_err(),
            "wrong-key boot signature must fail verification"
        );

        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn test_payload_pack_verify_and_tamper() {
        let temp = std::env::temp_dir().join(format!(
            "nilup-payload-test-{:x}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let source = temp.join("source");
        let out_dir = temp.join("payload");
        let key_path = temp.join("release.key");
        let trusted_dir = temp.join("keys").join("trusted");
        fs::create_dir_all(source.join("etc")).unwrap();
        fs::create_dir_all(source.join("usr/bin")).unwrap();
        fs::create_dir_all(&trusted_dir).unwrap();
        fs::write(source.join("etc/os-release"), b"NAME=OnuronOS\n").unwrap();
        fs::write(source.join("usr/bin/tool"), b"#!/bin/sh\necho hi\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                source.join("usr/bin/tool"),
                fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }

        cmd_keygen(&[key_path.to_string_lossy().to_string()]).unwrap();
        let pub_hex = fs::read_to_string(key_path.with_extension("pub")).unwrap();
        fs::write(trusted_dir.join("release.pub"), pub_hex.trim()).unwrap();

        cmd_payload_pack(&[
            source.to_string_lossy().to_string(),
            out_dir.to_string_lossy().to_string(),
            "--key".to_string(),
            key_path.to_string_lossy().to_string(),
            "--name".to_string(),
            "Payload Test".to_string(),
            "--version".to_string(),
            "2.0.0".to_string(),
        ])
        .unwrap();

        let key_dir = temp.join("keys");
        let manifest = nilupd::verify_payload(&out_dir, &key_dir).unwrap();
        assert_eq!(manifest.files.len(), 2);
        assert_eq!(manifest.format_version, PAYLOAD_FORMAT_VERSION);
        assert_eq!(manifest.format_version, 3);
        // v3 must declare every directory, with its mode, so the device can
        // create it and the digest covers it.
        for path in ["etc", "usr/bin"] {
            let dir = manifest
                .directories
                .iter()
                .find(|d| d.path == path)
                .unwrap_or_else(|| panic!("missing directory entry {path}"));
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let expected = fs::metadata(source.join(path))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777;
                assert_eq!(dir.mode, expected, "directory mode of {path}");
            }
        }
        let tool = manifest
            .files
            .iter()
            .find(|f| f.path == "usr/bin/tool")
            .expect("tool entry");
        assert_eq!(tool.mode, 0o755);
        assert!(out_dir.join("files/usr/bin/tool").is_file());

        // A tampered staged file must fail verification.
        fs::write(out_dir.join("files/etc/os-release"), b"TAMPERED\n").unwrap();
        assert!(nilupd::verify_payload(&out_dir, &key_dir).is_err());

        let _ = fs::remove_dir_all(temp);
    }

    #[cfg(unix)]
    #[test]
    fn test_payload_pack_rejects_symlinks() {
        let temp = std::env::temp_dir().join(format!(
            "nilup-symlink-test-{:x}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let source = temp.join("source");
        let key_path = temp.join("release.key");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("real"), b"data").unwrap();
        std::os::unix::fs::symlink("real", source.join("link")).unwrap();
        cmd_keygen(&[key_path.to_string_lossy().to_string()]).unwrap();

        let res = cmd_payload_pack(&[
            source.to_string_lossy().to_string(),
            temp.join("out").to_string_lossy().to_string(),
            "--key".to_string(),
            key_path.to_string_lossy().to_string(),
        ]);
        assert!(res.is_err(), "symlink sources must be rejected");
        let _ = fs::remove_dir_all(temp);
    }

    #[cfg(unix)]
    fn try_set_user_xattr(path: &Path) -> bool {
        use std::os::unix::ffi::OsStrExt;
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        let c_name = std::ffi::CString::new("user.test").unwrap();
        let value = b"value";
        unsafe {
            libc::setxattr(
                c_path.as_ptr(),
                c_name.as_ptr(),
                value.as_ptr() as *const libc::c_void,
                value.len(),
                0,
            ) == 0
        }
    }

    /// v3 end to end: pack (source modes + xattrs) → verify → apply, then read
    /// the applied tree back. Xattr assertions are skipped only when the host
    /// filesystem refuses `user.*`, which is reported rather than faked.
    #[cfg(unix)]
    #[test]
    fn test_payload_pack_v3_roundtrip_apply() {
        use std::os::unix::fs::PermissionsExt;

        let temp = std::env::temp_dir().join(format!(
            "nilup-v3-test-{:x}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let source = temp.join("source");
        let out_dir = temp.join("payload");
        let key_path = temp.join("release.key");
        let key_dir = temp.join("keys");
        let trusted_dir = key_dir.join("trusted");
        let install = temp.join("install");
        fs::create_dir_all(source.join("etc/app")).unwrap();
        fs::create_dir_all(source.join("usr/bin")).unwrap();
        fs::create_dir_all(&trusted_dir).unwrap();
        fs::write(source.join("etc/app/config"), b"key=value\n").unwrap();
        fs::write(source.join("usr/bin/tool"), b"#!/bin/sh\necho hi\n").unwrap();
        fs::set_permissions(source.join("etc/app"), fs::Permissions::from_mode(0o750)).unwrap();
        fs::set_permissions(
            source.join("usr/bin/tool"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();

        let xattrs_supported = {
            let ok = try_set_user_xattr(&source.join("etc/app/config"))
                && try_set_user_xattr(&source.join("etc/app"));
            if !ok {
                eprintln!("[nilup-test] skipping xattr assertions: filesystem refused user.*");
            }
            ok
        };

        cmd_keygen(&[key_path.to_string_lossy().to_string()]).unwrap();
        let pub_hex = fs::read_to_string(key_path.with_extension("pub")).unwrap();
        fs::write(trusted_dir.join("release.pub"), pub_hex.trim()).unwrap();

        let initial = b"initial-system-image".to_vec();
        nilupd::initialize_install_root(&install, &initial).unwrap();
        let current_hash = nilpkg::compute_sha256(&initial);

        cmd_payload_pack(&[
            source.to_string_lossy().to_string(),
            out_dir.to_string_lossy().to_string(),
            "--key".to_string(),
            key_path.to_string_lossy().to_string(),
            "--name".to_string(),
            "v3 Payload".to_string(),
            "--version".to_string(),
            "3.0.0".to_string(),
            "--current-hash".to_string(),
            current_hash,
        ])
        .unwrap();

        let manifest = nilupd::verify_payload(&out_dir, &key_dir).unwrap();
        assert_eq!(manifest.format_version, 3);
        let app_dir = manifest
            .directories
            .iter()
            .find(|d| d.path == "etc/app")
            .expect("etc/app directory entry");
        assert_eq!(app_dir.mode, 0o750);
        if xattrs_supported {
            let config = manifest
                .files
                .iter()
                .find(|f| f.path == "etc/app/config")
                .expect("config entry");
            assert!(
                config.xattrs.iter().any(|x| x.name == "user.test"),
                "pack must capture user.* xattrs from the source"
            );
            assert!(
                app_dir.xattrs.iter().any(|x| x.name == "user.test"),
                "pack must capture directory xattrs"
            );
        }

        nilupd::apply_payload(&out_dir, &install, &key_dir).unwrap();
        let meta = nilupd::check_slot(&install, "B").expect("slot B is complete");
        assert_eq!(meta.payload_format_version, 3);
        let tree = install.join("slots/B").join(&meta.tree);
        assert_eq!(
            fs::metadata(tree.join("etc/app"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o750,
            "the applied directory must keep its mode"
        );
        assert_eq!(
            fs::read(tree.join("usr/bin/tool")).unwrap(),
            b"#!/bin/sh\necho hi\n"
        );
        if xattrs_supported {
            let xattrs = nilupd::read_xattrs(&tree.join("etc/app")).unwrap();
            assert!(
                xattrs.iter().any(|x| x.name == "user.test"),
                "the applied directory xattr is missing"
            );
            let file_xattrs = nilupd::read_xattrs(&tree.join("etc/app/config")).unwrap();
            assert!(
                file_xattrs.iter().any(|x| x.name == "user.test"),
                "the applied file xattr is missing"
            );
        }

        let _ = fs::remove_dir_all(temp);
    }
}
