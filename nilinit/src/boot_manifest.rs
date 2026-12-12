// nilinit/src/boot_manifest.rs — boot-manifest verification (P1-1.1,
// ADR-0046 slice 1: software root / tamper evidence).
//
// When the bootloader passes `onuron.initramfs_sha256=<content_digest>`
// on the kernel command line, PID 1 verifies the signed boot manifest
// embedded in the initramfs (`/etc/nilos/boot-manifest.json` +
// `.sig`, Ed25519 over the exact manifest bytes, written by
// `build/mkinitramfs.py`) and refuses to supervise services — dropping
// to recovery — on any mismatch:
//   * signature does not verify under the manifest's own pubkey,
//   * bootloader digest != manifest content digest,
//   * recomputed live content digest != manifest content digest,
//   * canonical kernel cmdline hash != manifest cmdline hash.
// In QEMU the "bootloader" is the harness, so this proves the
// checking code and tamper evidence, not a hardware root of trust;
// the success log line says so. With no digest parameter (every
// legacy boot path) verification is skipped untouched.

use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

pub const PARAM_PREFIX: &str = "onuron.initramfs_sha256=";
pub const MANIFEST_REL: &str = "etc/nilos/boot-manifest.json";
pub const SIG_REL: &str = "etc/nilos/boot-manifest.sig";
/// "root" is excluded because the kernel's initramfs unpack creates
/// /root in the live tree (measured: the only staging/live divergence).
const EXCLUDED_TOPDIRS: &[&str] = &["proc", "sys", "dev", "run", "tmp", "data", "root"];

#[derive(Deserialize)]
struct BootManifest {
    format: u64,
    signer: String,
    pubkey_hex: String,
    /// Recorded for the bootloader anchor; nilinit cannot re-read the
    /// kernel image after unpack, so it is parsed but not compared here.
    #[allow(dead_code)]
    kernel_sha256: String,
    cmdline_sha256: String,
    content_sha256: String,
}

/// Extract `onuron.initramfs_sha256=` value from a kernel command line.
pub fn param_value(cmdline: &str) -> Option<String> {
    cmdline
        .split_whitespace()
        .find_map(|tok| tok.strip_prefix(PARAM_PREFIX).map(|v| v.to_string()))
}

/// Canonical cmdline hash: the digest token removed, whitespace
/// collapsed. Must match `boot_cmdline_sha256` in mkinitramfs.py.
pub fn canonical_cmdline_sha256(cmdline: &str) -> String {
    let kept: Vec<&str> = cmdline
        .split_whitespace()
        .filter(|tok| !tok.starts_with(PARAM_PREFIX))
        .collect();
    let canonical = kept.join(" ");
    let mut h = Sha256::new();
    h.update(canonical.as_bytes());
    format!("{:x}", h.finalize())
}

fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    format!("{:x}", h.finalize())
}

/// Content digest over a rootfs tree. Must match
/// `boot_content_digest` in build/mkinitramfs.py byte-for-byte:
/// sorted relative paths; `D <rel>` dirs, `F <rel> <size> <sha256>`
/// files, `L <rel> <target>` symlinks; excluded top-level dirs and
/// the boot-manifest files themselves are skipped.
pub fn content_digest(root: &Path) -> Result<String, String> {
    let mut entries: Vec<(String, String)> = Vec::new();
    collect(root, "", &mut entries)?;
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut h = Sha256::new();
    for (_, line) in &entries {
        h.update(line.as_bytes());
    }
    Ok(format!("{:x}", h.finalize()))
}

/// Sorted entry lines (debug aid; same set `content_digest` hashes).
fn collect_lines(root: &Path) -> Result<Vec<String>, String> {
    let mut entries: Vec<(String, String)> = Vec::new();
    collect(root, "", &mut entries)?;
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries
        .into_iter()
        .map(|(_, line)| line.trim_end().to_string())
        .collect())
}

fn collect(root: &Path, rel: &str, out: &mut Vec<(String, String)>) -> Result<(), String> {
    let dir = if rel.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    };
    let read = fs::read_dir(&dir).map_err(|e| format!("read_dir {rel}: {e}"))?;
    let mut names: Vec<String> = read
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect();
    names.sort();
    for name in names {
        let child = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        if rel.is_empty() && EXCLUDED_TOPDIRS.contains(&name.as_str()) {
            continue;
        }
        if child == MANIFEST_REL || child == SIG_REL {
            continue;
        }
        let path: PathBuf = root.join(&child);
        let md = fs::symlink_metadata(&path).map_err(|e| format!("stat {child}: {e}"))?;
        let ft = md.file_type();
        if ft.is_symlink() {
            let target = fs::read_link(&path)
                .map_err(|e| format!("readlink {child}: {e}"))?
                .to_string_lossy()
                .into_owned();
            out.push((child.clone(), format!("L {child} {target}\n")));
        } else if ft.is_dir() {
            out.push((child.clone(), format!("D {child}\n")));
            collect(root, &child, out)?;
        } else if ft.is_file() {
            let data = fs::read(&path).map_err(|e| format!("read {child}: {e}"))?;
            out.push((
                child.clone(),
                format!("F {child} {} {}\n", data.len(), sha256_hex(&data)),
            ));
        }
        // Other types (sockets, fifos, devices) are not measured
        // content — same exclusion as the builder.
    }
    Ok(())
}

fn hex_decode(s: &str) -> Result<Vec<u8>, String> {
    if !s.len().is_multiple_of(2) {
        return Err("odd-length hex".into());
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    let val = |b: u8| -> Result<u8, String> {
        match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            b'A'..=b'F' => Ok(b - b'A' + 10),
            _ => Err("invalid hex digit".into()),
        }
    };
    for pair in bytes.chunks(2) {
        out.push((val(pair[0])? << 4) | val(pair[1])?);
    }
    Ok(out)
}

/// Verify against an explicit cmdline + root (testable); `Ok(None)`
/// means no bootloader digest was supplied and verification was
/// skipped. `Ok(Some(signer))` is a verified boot.
pub fn verify_with(cmdline: &str, root: &Path) -> Result<Option<String>, String> {
    let Some(expected) = param_value(cmdline) else {
        return Ok(None);
    };
    let manifest_bytes =
        fs::read(root.join(MANIFEST_REL)).map_err(|e| format!("boot manifest unreadable ({e})"))?;
    let sig_hex = fs::read_to_string(root.join(SIG_REL))
        .map_err(|e| format!("boot manifest signature unreadable ({e}"))?;
    let manifest: BootManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| format!("boot manifest unparseable: {e}"))?;
    if manifest.format != 1 {
        return Err(format!(
            "unsupported boot manifest format {}",
            manifest.format
        ));
    }
    // Signature over the exact manifest bytes, key from the manifest.
    let pub_bytes =
        hex_decode(manifest.pubkey_hex.trim()).map_err(|e| format!("manifest pubkey: {e}"))?;
    let pub_arr: [u8; 32] = pub_bytes
        .as_slice()
        .try_into()
        .map_err(|_| "manifest pubkey is not 32 bytes".to_string())?;
    let verifying = ed25519_dalek::VerifyingKey::from_bytes(&pub_arr)
        .map_err(|e| format!("manifest pubkey invalid: {e}"))?;
    let sig_bytes = hex_decode(sig_hex.trim()).map_err(|e| format!("manifest signature: {e}"))?;
    let sig_arr: [u8; 64] = sig_bytes
        .as_slice()
        .try_into()
        .map_err(|_| "manifest signature is not 64 bytes".to_string())?;
    let signature = ed25519_dalek::Signature::from_bytes(&sig_arr);
    verifying
        .verify_strict(&manifest_bytes, &signature)
        .map_err(|e| format!("boot manifest signature invalid: {e}"))?;
    // Bootloader anchor must name this exact signed content.
    if expected != manifest.content_sha256 {
        return Err(
            "bootloader digest does not match signed manifest (wrong or tampered image?)".into(),
        );
    }
    // Live tree must still match what was signed.
    let live = content_digest(root)?;
    if live != manifest.content_sha256 {
        if cmdline
            .split_whitespace()
            .any(|t| t == "onuron.boot_manifest_debug=1")
        {
            if let Ok(entries) = collect_lines(root) {
                for line in &entries {
                    crate::kmsg(&format!("BOOTDIGEST {line}"));
                }
                crate::kmsg(&format!("BOOTDIGEST computed={live}"));
            }
        }
        return Err("initramfs content digest mismatch (tampered image?)".into());
    }
    // The command line itself must be the signed one.
    if canonical_cmdline_sha256(cmdline) != manifest.cmdline_sha256 {
        return Err("kernel command line does not match signed manifest".into());
    }
    Ok(Some(manifest.signer))
}

/// Production entry: real /proc/cmdline and real root.
pub fn verify() -> Result<Option<String>, String> {
    let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    verify_with(&cmdline, Path::new("/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    // Cross-check constants computed by build/mkinitramfs.py
    // (boot_content_digest / boot_cmdline_sha256) over the same
    // fixture shape: etc/nilos/services.toml='[x]\n',
    // usr/bin/nilinit='\x7fELF-fake', usr/bin/init -> nilinit.
    const FIXTURE_DIGEST: &str = "520312095914cefa898438702a0e63d59c7d8828ba2b658a5dc02dce5aa10831";
    const FIXTURE_CMDLINE_HASH: &str =
        "fa99a2f5137fe7c03c96cd16d4a52c231c7dc407a7d788ecd68692aa45461921";
    const BASE_CMDLINE: &str = "console=ttyS0 init=/init panic=-1 onuron.readiness_ms=45000";

    fn fixture_tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("etc/nilos")).unwrap();
        fs::create_dir_all(root.join("usr/bin")).unwrap();
        fs::write(root.join("etc/nilos/services.toml"), "[x]\n").unwrap();
        fs::write(root.join("usr/bin/nilinit"), b"\x7fELF-fake").unwrap();
        std::os::unix::fs::symlink("nilinit", root.join("usr/bin/init")).unwrap();
        dir
    }

    fn sign_fixture(root: &Path, seed_byte: u8) -> (String, String) {
        let content = content_digest(root).unwrap();
        let key = SigningKey::from_bytes(&[seed_byte; 32]);
        let manifest = serde_json::json!({
            "format": 1,
            "signer": "TEST-ONLY-NOT-A-RELEASE-KEY",
            "arch": "x86_64",
            "pubkey_hex": hex_of(&key.verifying_key().to_bytes()),
            "kernel_sha256": "",
            "cmdline_sha256": canonical_cmdline_sha256(BASE_CMDLINE),
            "content_sha256": content,
        });
        let bytes = serde_json::to_vec(&manifest).unwrap();
        let sig = key.sign(&bytes);
        fs::write(root.join(MANIFEST_REL), &bytes).unwrap();
        fs::write(root.join(SIG_REL), format!("{}\n", hex_of(&sig.to_bytes()))).unwrap();
        (content, BASE_CMDLINE.to_string())
    }

    fn hex_of(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn content_digest_matches_python_builder() {
        let dir = fixture_tree();
        assert_eq!(content_digest(dir.path()).unwrap(), FIXTURE_DIGEST);
    }

    #[test]
    fn canonical_cmdline_hash_matches_python_builder() {
        assert_eq!(canonical_cmdline_sha256(BASE_CMDLINE), FIXTURE_CMDLINE_HASH);
        let with_param = format!("{BASE_CMDLINE} onuron.initramfs_sha256=deadbeef");
        assert_eq!(canonical_cmdline_sha256(&with_param), FIXTURE_CMDLINE_HASH);
    }

    #[test]
    fn no_param_skips_verification() {
        let dir = fixture_tree();
        assert_eq!(verify_with(BASE_CMDLINE, dir.path()).unwrap(), None);
    }

    #[test]
    fn good_manifest_verifies() {
        let dir = fixture_tree();
        let (content, base) = sign_fixture(dir.path(), 7);
        let cmdline = format!("{base} onuron.initramfs_sha256={content}");
        let signer = verify_with(&cmdline, dir.path())
            .unwrap()
            .expect("verified");
        assert_eq!(signer, "TEST-ONLY-NOT-A-RELEASE-KEY");
    }

    #[test]
    fn tampered_content_is_refused() {
        let dir = fixture_tree();
        let (content, base) = sign_fixture(dir.path(), 7);
        fs::write(dir.path().join("usr/bin/nilinit"), b"pwned").unwrap();
        let cmdline = format!("{base} onuron.initramfs_sha256={content}");
        let err = verify_with(&cmdline, dir.path()).unwrap_err();
        assert!(err.contains("content digest mismatch"), "{err}");
    }

    #[test]
    fn wrong_key_signature_is_refused() {
        let dir = fixture_tree();
        let (content, base) = sign_fixture(dir.path(), 7);
        // Re-sign the same manifest bytes with a different key: the
        // embedded pubkey no longer matches the signature.
        let bytes = fs::read(dir.path().join(MANIFEST_REL)).unwrap();
        let other = SigningKey::from_bytes(&[9u8; 32]);
        let sig = other.sign(&bytes);
        fs::write(
            dir.path().join(SIG_REL),
            format!("{}\n", hex_of(&sig.to_bytes())),
        )
        .unwrap();
        let cmdline = format!("{base} onuron.initramfs_sha256={content}");
        let err = verify_with(&cmdline, dir.path()).unwrap_err();
        assert!(err.contains("signature invalid"), "{err}");
    }

    #[test]
    fn bootloader_digest_mismatch_is_refused() {
        let dir = fixture_tree();
        let (_content, base) = sign_fixture(dir.path(), 7);
        let cmdline = format!("{base} onuron.initramfs_sha256={}", "0".repeat(64));
        let err = verify_with(&cmdline, dir.path()).unwrap_err();
        assert!(err.contains("bootloader digest"), "{err}");
    }
}
