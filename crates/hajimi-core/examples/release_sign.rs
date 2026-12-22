//! 修改点(S6-06): 离线 Ed25519 发布密钥生成、更新清单签名与严格验签工具（复用 updater 核心实现，零新增依赖）。
//!
//! 用法：
//!   cargo run --offline --locked -p hajimi-core --example release_sign -- keygen --out-dir <dir>
//!   cargo run --offline --locked -p hajimi-core --example release_sign -- sign-manifest --key-file <private.key.b64> --manifest <manifest.json> --out <windows-x64.json>
//!   cargo run --offline --locked -p hajimi-core --example release_sign -- verify-manifest --public-key <pub.b64|file> --envelope <windows-x64.json>

use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use ed25519_dalek::SigningKey;
use hajimi_core::{
    updater::{
        decode_public_key_b64, sign_manifest_envelope, verify_signed_envelope, UpdateManifest,
    },
    Zeroizing,
};
use std::{
    env,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process::ExitCode,
};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    let Some(cmd) = args.first().map(String::as_str) else {
        return Err(usage());
    };
    let rest = &args[1..];
    match cmd {
        "keygen" => cmd_keygen(rest),
        "sign-manifest" => cmd_sign_manifest(rest),
        "verify-manifest" => cmd_verify_manifest(rest),
        "-h" | "--help" => {
            println!("{}", usage());
            Ok(())
        }
        other => Err(format!("unknown subcommand '{other}'\n{}", usage())),
    }
}

fn usage() -> String {
    concat!(
        "Usage:\n",
        "  release_sign keygen --out-dir <dir>\n",
        "  release_sign sign-manifest --key-file <seed.b64> --manifest <manifest.json> --out <envelope.json>\n",
        "  release_sign verify-manifest --public-key <base64-or-file> --envelope <envelope.json>"
    )
    .to_owned()
}

fn parse_flag<'a>(args: &'a [String], name: &str) -> Result<&'a str, String> {
    let mut i = 0;
    while i < args.len() {
        if args[i] == name {
            let val = args
                .get(i + 1)
                .ok_or_else(|| format!("missing value for {name}"))?;
            return Ok(val.as_str());
        }
        i += 1;
    }
    Err(format!("missing required flag {name}"))
}

fn write_exclusive(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| format!("failed to create {}: {e}", path.display()))?;
    f.write_all(bytes)
        .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
    f.sync_all()
        .map_err(|e| format!("failed to sync {}: {e}", path.display()))
}

fn cmd_keygen(args: &[String]) -> Result<(), String> {
    let out_dir = PathBuf::from(parse_flag(args, "--out-dir")?);
    fs::create_dir_all(&out_dir)
        .map_err(|e| format!("failed to create directory {}: {e}", out_dir.display()))?;

    let mut seed = Zeroizing::new([0u8; 32]);
    getrandom::fill(seed.as_mut()).map_err(|e| format!("OS CSPRNG failure: {e}"))?;
    let signing_key = SigningKey::from_bytes(&seed);
    let verifying_bytes = signing_key.verifying_key().to_bytes();

    let priv_b64 = Zeroizing::new(format!("{}\n", BASE64_STANDARD.encode(*seed)));
    let pub_b64 = BASE64_STANDARD.encode(verifying_bytes);

    let priv_path = out_dir.join("release-signing.seed.b64");
    let pub_path = out_dir.join("release-verifying.pub.b64");
    write_exclusive(&priv_path, priv_b64.as_bytes())?;
    write_exclusive(&pub_path, format!("{pub_b64}\n").as_bytes())?;

    println!("Generated offline Ed25519 keypair:");
    println!("  Private seed (KEEP OFFLINE): {}", priv_path.display());
    println!("  Public key file:             {}", pub_path.display());
    println!("  DEFAULT_RELEASE_PUBLIC_KEY_B64 = \"{pub_b64}\"");
    Ok(())
}

fn read_seed(path: &Path) -> Result<Zeroizing<[u8; 32]>, String> {
    let raw = Zeroizing::new(
        fs::read_to_string(path)
            .map_err(|e| format!("failed to read key file {}: {e}", path.display()))?,
    );
    let decoded = Zeroizing::new(
        BASE64_STANDARD
            .decode(raw.trim().as_bytes())
            .map_err(|_| "invalid base64 in signing seed file".to_owned())?,
    );
    let arr: [u8; 32] = decoded
        .as_slice()
        .try_into()
        .map_err(|_| "signing seed must decode to exactly 32 bytes".to_owned())?;
    Ok(Zeroizing::new(arr))
}

fn cmd_sign_manifest(args: &[String]) -> Result<(), String> {
    let key_file = PathBuf::from(parse_flag(args, "--key-file")?);
    let manifest_path = PathBuf::from(parse_flag(args, "--manifest")?);
    let out_path = PathBuf::from(parse_flag(args, "--out")?);

    let seed = read_seed(&key_file)?;
    let manifest_text = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("failed to read manifest {}: {e}", manifest_path.display()))?;
    let manifest: UpdateManifest = serde_json::from_str(&manifest_text)
        .map_err(|e| format!("invalid UpdateManifest JSON: {e}"))?;

    let (envelope_bytes, pub_bytes) = sign_manifest_envelope(&manifest, &seed)
        .map_err(|e| format!("sign_manifest_envelope failed: {}", e.message.key))?;
    // 签名后立刻用生产验签路径自检（涵盖签名、schema、SemVer、HTTPS URL 与 SHA-256 校验）
    let verified = verify_signed_envelope(&envelope_bytes, &pub_bytes)
        .map_err(|e| format!("post-sign verification failed: {}", e.message.key))?;

    if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create output dir {}: {e}", parent.display()))?;
    }
    fs::write(&out_path, &envelope_bytes)
        .map_err(|e| format!("failed to write envelope {}: {e}", out_path.display()))?;

    println!(
        "Signed and verified manifest version {} -> {}",
        verified.version,
        out_path.display()
    );
    println!(
        "  Public key (base64): {}",
        BASE64_STANDARD.encode(pub_bytes)
    );
    Ok(())
}

fn cmd_verify_manifest(args: &[String]) -> Result<(), String> {
    let pub_arg = parse_flag(args, "--public-key")?;
    let envelope_path = PathBuf::from(parse_flag(args, "--envelope")?);

    let pub_b64 = if Path::new(pub_arg).is_file() {
        fs::read_to_string(pub_arg)
            .map_err(|e| format!("failed to read public key file {pub_arg}: {e}"))?
    } else {
        pub_arg.to_owned()
    };
    let pub_bytes = decode_public_key_b64(pub_b64.trim())
        .map_err(|e| format!("invalid Ed25519 public key: {}", e.message.key))?;

    let envelope_bytes = fs::read(&envelope_path)
        .map_err(|e| format!("failed to read envelope {}: {e}", envelope_path.display()))?;
    let manifest = verify_signed_envelope(&envelope_bytes, &pub_bytes)
        .map_err(|e| format!("verification failed: {}", e.message.key))?;

    println!("Verification OK:");
    println!("  schema_version:   {}", manifest.schema_version);
    println!("  version:          {}", manifest.version);
    println!("  published_at:     {}", manifest.published_at);
    println!("  installer_url:    {}", manifest.installer_url);
    println!("  installer_sha256: {}", manifest.installer_sha256);
    println!("  portable_url:     {}", manifest.portable_url);
    println!("  portable_sha256:  {}", manifest.portable_sha256);
    println!("  notes_url:        {}", manifest.notes_url);
    Ok(())
}
