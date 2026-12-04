// SPDX-License-Identifier: GPL-3.0-or-later
//! `install.sh --caretaker`, staged with `--root` into a temp dir. Every download is a
//! `file://` fake built here: these tests never reach the network.
use garrix_core::config::Config;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const LLAMA_TAG: &str = "b12774";
const PINNED_LLAMA_ARM64: &str = "068e15b27cfaf2733855c313baad26fbce84952cbb770500e806073c41aa4214";
const PINNED_MODEL: &str = "aaf42c8b7c3cab2bf3d69c355048d4a0ee9973d48f16c731c0520ee914699223";

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn sh(cmd: &str, dir: &Path) {
    let out = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{cmd}: {out:?}");
}

fn sha256(file: &Path) -> String {
    let out = Command::new("sha256sum").arg(file).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dest = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), dest).unwrap();
        }
    }
}

/// The fake downloads, built once per test binary (under target/, as they hold a copy of
/// the garrix binary).
struct Fakes {
    release_url: String,
    llama_url: String,
    llama_sha: String,
    model_url: String,
    model_sha: String,
}

fn fakes() -> &'static Fakes {
    static FAKES: OnceLock<Fakes> = OnceLock::new();
    FAKES.get_or_init(|| {
        let d = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("install-fakes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        // fakes left by earlier runs whose process is gone
        for e in std::fs::read_dir(env!("CARGO_TARGET_TMPDIR"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some(pid) = name.strip_prefix("install-fakes-")
                && !Path::new("/proc").join(pid).exists()
            {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }

        // a Garrix release for aarch64 (the harness's default GARRIX_ARCH), holding this build
        let rel = d.join("release");
        let g = d.join("stage/garrix");
        std::fs::create_dir_all(&g).unwrap();
        std::fs::copy(env!("CARGO_BIN_EXE_garrix"), g.join("garrix")).unwrap();
        copy_dir(&repo().join("deploy"), &g.join("deploy"));
        std::fs::copy(
            repo().join("garrix.example.toml"),
            g.join("garrix.example.toml"),
        )
        .unwrap();
        std::fs::create_dir_all(&rel).unwrap();
        sh(
            "tar -czf ../release/garrix-aarch64-linux.tar.gz garrix",
            &d.join("stage"),
        );
        sh("sha256sum garrix-aarch64-linux.tar.gz > SHA256SUMS", &rel);
        std::fs::remove_dir_all(d.join("stage")).unwrap();

        // llama.cpp's prebuilt tarball
        let l = d.join("llama-stage").join(format!("llama-{LLAMA_TAG}"));
        std::fs::create_dir_all(&l).unwrap();
        std::fs::write(
            l.join("llama-server"),
            "#!/bin/sh\necho 'version: 1 (fake b12774)'\n",
        )
        .unwrap();
        std::fs::write(l.join("libfake.so"), "not really a library\n").unwrap();
        sh(
            &format!("chmod 755 llama-{LLAMA_TAG}/llama-server"),
            &d.join("llama-stage"),
        );
        let llama = d.join("llama");
        std::fs::create_dir_all(&llama).unwrap();
        let mut llama_sha = String::new();
        for a in ["arm64", "x64"] {
            let name = format!("llama-{LLAMA_TAG}-bin-ubuntu-{a}.tar.gz");
            sh(
                &format!("tar -czf ../llama/{name} llama-{LLAMA_TAG}"),
                &d.join("llama-stage"),
            );
            if a == "arm64" {
                llama_sha = sha256(&llama.join(&name));
            }
        }

        let model = d.join("model.gguf");
        std::fs::write(&model, "GGUF fake model\n").unwrap();

        Fakes {
            release_url: format!("file://{}", rel.display()),
            llama_url: format!("file://{}", llama.display()),
            llama_sha,
            model_sha: sha256(&model),
            model_url: format!("file://{}", model.display()),
        }
    })
}

/// One run of install.sh: a fresh `--root`, the fakes wired in through the override env vars.
pub struct Install {
    pub root: PathBuf,
    args: Vec<String>,
    env: Vec<(String, String)>,
}

pub struct Run {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

impl Install {
    pub fn new(tag: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("garrix-install-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let f = fakes();
        let env = [
            ("GARRIX_ARCH", "aarch64"),
            ("GARRIX_GLIBC_VERSION", "2.41"),
            ("GARRIX_FREE_KB", "100000000"),
            ("GARRIX_RELEASE_URL", &f.release_url),
            ("GARRIX_LLAMA_URL", &f.llama_url),
            ("GARRIX_LLAMA_SHA256", &f.llama_sha),
            ("GARRIX_MODEL_URL", &f.model_url),
            ("GARRIX_MODEL_SHA256", &f.model_sha),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        Install {
            root,
            args: vec!["--caretaker".into()],
            env,
        }
    }

    /// Set (or replace) an environment variable for the run.
    pub fn env(mut self, key: &str, value: &str) -> Self {
        self.env.retain(|(k, _)| k != key);
        self.env.push((key.into(), value.into()));
        self
    }

    /// Replace the flags (`--root R` is always added).
    pub fn args(mut self, args: &[&str]) -> Self {
        self.args = args.iter().map(|a| a.to_string()).collect();
        self
    }

    pub fn path(&self, p: &str) -> PathBuf {
        self.root.join(p.trim_start_matches('/'))
    }

    pub fn run(&self) -> Run {
        // a hung installer fails the test instead of hanging the suite
        let mut c = Command::new("timeout");
        c.args(["300", "sh"])
            .arg(repo().join("install.sh"))
            .args(&self.args)
            .arg("--root")
            .arg(&self.root);
        clean_env(&mut c);
        c.envs(self.env.iter().map(|(k, v)| (k, v)));
        let out = c.output().unwrap();
        Run {
            ok: out.status.success(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }
}

impl Drop for Install {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// No GARRIX_* from the environment running the tests leaks into the script.
fn clean_env(c: &mut Command) {
    for (k, _) in std::env::vars() {
        if k.starts_with("GARRIX_") {
            c.env_remove(k);
        }
    }
}

/// Source install.sh without running main, then run `script` (e.g. `llama_sha arm64`).
fn sourced(env: &[(&str, &str)], script: &str) -> String {
    let mut c = Command::new("sh");
    c.arg("-c")
        .arg(format!(". ./install.sh; {script}"))
        .current_dir(repo());
    clean_env(&mut c);
    c.env("GARRIX_INSTALL_NO_MAIN", "1")
        .envs(env.iter().copied());
    let out = c.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[test]
fn prebuilt_llama_is_installed() {
    let i = Install::new("prebuilt");
    let r = i.run();
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    let dir = i.path("/usr/local/lib/garrix-llama");
    assert!(dir.join("llama-server").is_file(), "{}", r.stdout);
    assert!(dir.join("libfake.so").is_file());
    assert_eq!(
        std::fs::read_to_string(dir.join("VERSION")).unwrap().trim(),
        LLAMA_TAG
    );
    let unit = std::fs::read_to_string(i.path("/etc/systemd/system/garrix-model.service")).unwrap();
    assert!(
        unit.contains("ExecStart=/usr/local/lib/garrix-llama/llama-server "),
        "{unit}"
    );

    // a second run leaves it alone
    let r = i.run();
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    assert!(
        r.stdout.contains("llama.cpp b12774 already installed"),
        "{}",
        r.stdout
    );
}

#[test]
fn llama_checksum_mismatch_installs_nothing() {
    let i = Install::new("mismatch").env("GARRIX_LLAMA_SHA256", &"0".repeat(64));
    let r = i.run();
    assert!(!r.ok, "{}", r.stdout);
    assert!(r.stderr.contains("checksum mismatch"), "{}", r.stderr);
    assert!(!i.path("/usr/local/lib/garrix-llama").exists());
    assert!(!i.path("/usr/local/lib/garrix-llama.new").exists());
}

#[test]
fn checksum_override_needs_its_url() {
    assert_eq!(
        sourced(&[("GARRIX_LLAMA_SHA256", "bad")], "llama_sha arm64"),
        PINNED_LLAMA_ARM64
    );
    assert_eq!(
        sourced(
            &[
                ("GARRIX_LLAMA_SHA256", "bad"),
                ("GARRIX_LLAMA_URL", "file:///x")
            ],
            "llama_sha arm64"
        ),
        "bad"
    );
    assert_eq!(
        sourced(&[("GARRIX_MODEL_SHA256", "bad")], "model_sha"),
        PINNED_MODEL
    );
    assert_eq!(
        sourced(
            &[
                ("GARRIX_MODEL_SHA256", "bad"),
                ("GARRIX_MODEL_URL", "file:///x")
            ],
            "model_sha"
        ),
        "bad"
    );
}

#[test]
fn glibc_version_is_compared_as_numbers() {
    let ok = |v: &str| {
        sourced(
            &[("GARRIX_GLIBC_VERSION", v)],
            "if glibc_ok; then echo yes; else echo no; fi",
        )
    };
    assert_eq!(ok("2.41"), "yes");
    assert_eq!(ok("2.38"), "yes");
    assert_eq!(ok("2.36"), "no");
    assert_eq!(ok("2.4"), "no");
    assert_eq!(ok("3.0"), "yes");
}

#[test]
fn old_glibc_builds_from_source() {
    let i = Install::new("source").env("GARRIX_GLIBC_VERSION", "2.36");
    let r = i.run();
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    let both = format!("{}{}", r.stdout, r.stderr);
    assert!(
        both.contains("building llama.cpp b12774 from source"),
        "{both}"
    );
    assert!(
        r.stdout.contains("(staging, skipped) git clone"),
        "{}",
        r.stdout
    );
    assert!(!i.path("/usr/local/lib/garrix-llama").exists());
}

#[test]
fn unsupported_arch_is_refused() {
    let i = Install::new("arch").env("GARRIX_ARCH", "armv7l");
    let r = i.run();
    assert!(!r.ok, "{}", r.stdout);
    assert!(
        r.stderr
            .contains("the caretaker needs a 64-bit OS (aarch64 or x86_64)"),
        "{}",
        r.stderr
    );
    assert!(!i.path("/usr/local/lib/garrix-llama").exists());
    assert!(
        !i.path("/usr/local/bin/garrix").exists(),
        "refused before installing anything"
    );
}

#[test]
fn caretaker_conflicts_with_outpost_and_uninstall() {
    let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFake garrix-caretaker";
    for args in [
        &["--caretaker", "--uninstall"][..],
        &["--caretaker", "--outpost-remove"][..],
        &["--caretaker", "--outpost", key][..],
    ] {
        let i = Install::new("conflict").args(args);
        let r = i.run();
        assert!(!r.ok, "{args:?}: {}", r.stdout);
        assert!(
            r.stderr
                .contains("--caretaker doesn't go with --outpost, --outpost-remove or --uninstall"),
            "{args:?}: {}",
            r.stderr
        );
        assert!(!i.path("/usr/local/bin/garrix").exists());
    }
}

const MODEL: &str = "/usr/local/share/garrix-model/model.gguf";
const KEY: &str = "/var/lib/garrix/caretaker_key";

fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

fn missing_url(i: &Install, name: &str) -> String {
    format!("file://{}", i.path(&format!("/nowhere/{name}")).display())
}

#[test]
fn caretaker_install_end_to_end() {
    let i = Install::new("e2e");
    let r = i.run();
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);

    let model = i.path(MODEL);
    assert_eq!(
        std::fs::read_to_string(&model).unwrap(),
        "GGUF fake model\n"
    );
    assert_eq!(mode(&model), 0o644);
    assert_eq!(mode(model.parent().unwrap()), 0o755);
    assert!(!i.path(&format!("{MODEL}.part")).exists());

    let key = i.path(KEY);
    let public = i.path(&format!("{KEY}.pub"));
    assert_eq!(mode(&key), 0o600);
    assert_eq!(mode(&public), 0o644);

    let cfg = Config::load(&i.path("/etc/garrix/garrix.toml")).unwrap();
    assert!(cfg.caretaker.enabled && !cfg.caretaker.fixes);

    let public = std::fs::read_to_string(&public).unwrap();
    let public = public.trim();
    assert!(public.starts_with("ssh-ed25519 "), "{public}");
    assert!(
        r.stdout.contains(&format!("--outpost \"{public}\"")),
        "{}",
        r.stdout
    );
    assert!(r.stdout.contains("set outpost = true"), "{}", r.stdout);
    assert!(
        r.stdout.contains("Caretaker: on (fixes off;"),
        "{}",
        r.stdout
    );
    assert!(
        r.stdout.contains("garrix ask \"is anything wrong?\""),
        "{}",
        r.stdout
    );
    // a first install starts Garrix before the caretaker steps (so the wall is up even if
    // one fails), then restarts it once, after the caretaker is on
    assert_eq!(
        r.stdout.matches("systemctl enable --now garrix\n").count(),
        1,
        "{}",
        r.stdout
    );
    assert_eq!(
        r.stdout.matches("systemctl restart garrix\n").count(),
        1,
        "{}",
        r.stdout
    );
    let start = r.stdout.find("Starting Garrix").expect(&r.stdout);
    let llama = r.stdout.find("Downloading llama-").expect(&r.stdout);
    let on = r.stdout.find("caretaker on in").expect(&r.stdout);
    let restart = r.stdout.find("Restarting Garrix").expect(&r.stdout);
    assert!(start < llama && on < restart, "{}", r.stdout);
    // root never chowns the files the garrix user can plant symlinks next to
    for line in r.stdout.lines().filter(|l| l.contains("chown")) {
        assert!(
            !line.contains("garrix.toml") && !line.contains("caretaker_key"),
            "{line}"
        );
    }
    assert!(
        r.stdout.contains("systemctl restart garrix-model"),
        "{}",
        r.stdout
    );
}

#[test]
fn rerun_keeps_key_and_skips_downloads() {
    let i = Install::new("rerun");
    let r = i.run();
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    let key = std::fs::read(i.path(KEY)).unwrap();

    let model_url = missing_url(&i, "model.gguf");
    let llama_url = missing_url(&i, "llama");
    let i = i
        .env("GARRIX_MODEL_URL", &model_url)
        .env("GARRIX_LLAMA_URL", &llama_url);
    let r = i.run();
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    assert_eq!(std::fs::read(i.path(KEY)).unwrap(), key);
    assert!(r.stdout.contains("already installed"), "{}", r.stdout);
    assert!(
        r.stdout.contains("model is already in place"),
        "{}",
        r.stdout
    );
}

#[test]
fn interrupted_model_download_is_not_used() {
    let i = Install::new("interrupted");
    let part = i.path(&format!("{MODEL}.part"));
    std::fs::create_dir_all(part.parent().unwrap()).unwrap();
    std::fs::write(&part, "half a model").unwrap();
    let bad = missing_url(&i, "model.gguf");
    let good = fakes().model_url.clone();

    let i = i.env("GARRIX_MODEL_URL", &bad);
    let r = i.run();
    assert!(!r.ok, "{}", r.stdout);
    assert!(
        r.stderr.contains("run the same command again"),
        "{}",
        r.stderr
    );
    assert!(!i.path(MODEL).exists());

    let i = i.env("GARRIX_MODEL_URL", &good);
    let r = i.run();
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    assert_eq!(
        std::fs::read_to_string(i.path(MODEL)).unwrap(),
        "GGUF fake model\n"
    );
}

#[test]
fn model_checksum_mismatch_installs_nothing() {
    let i = Install::new("model-mismatch").env("GARRIX_MODEL_SHA256", &"0".repeat(64));
    let r = i.run();
    assert!(!r.ok, "{}", r.stdout);
    assert!(r.stderr.contains("checksum mismatch"), "{}", r.stderr);
    assert!(!i.path(MODEL).exists());
    assert!(!i.path(&format!("{MODEL}.part")).exists());
}

#[test]
fn too_little_space_stops_before_download() {
    let i = Install::new("space").env("GARRIX_FREE_KB", "100000");
    // a half download is kept for the next run to resume
    let part = i.path(&format!("{MODEL}.part"));
    std::fs::create_dir_all(part.parent().unwrap()).unwrap();
    std::fs::write(&part, "half a model").unwrap();
    let r = i.run();
    assert!(!r.ok, "{}", r.stdout);
    assert!(
        r.stderr
            .contains("the rest of the model download needs about 1421 MB free in /usr/local/share; only 97 MB free"),
        "{}",
        r.stderr
    );
    assert!(!i.path(MODEL).exists());
    assert_eq!(std::fs::read_to_string(&part).unwrap(), "half a model");
    assert!(i.path("/usr/local/bin/garrix").exists());
    // checked before llama.cpp (maybe a half-hour build) ...
    assert!(
        !i.path("/usr/local/lib/garrix-llama").exists(),
        "{}",
        r.stdout
    );
    // ... and after Garrix was started, so the wall is up anyway
    assert!(
        r.stdout.contains("systemctl enable --now garrix\n"),
        "{}",
        r.stdout
    );
}

#[test]
fn summary_says_when_fixes_are_on() {
    let i = Install::new("fixes-on");
    let r = i.run();
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    let cfg = i.path("/etc/garrix/garrix.toml");
    let text = std::fs::read_to_string(&cfg).unwrap();
    assert!(text.contains("fixes = false"), "{text}");
    std::fs::write(&cfg, text.replace("fixes = false", "fixes = true")).unwrap();
    let r = i.run();
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    assert!(
        r.stdout.contains("Caretaker: on (fixes on;"),
        "{}",
        r.stdout
    );
}

#[test]
fn odd_public_key_is_not_printed() {
    let i = Install::new("odd-pub");
    let r = i.run();
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    let public = i.path(&format!("{KEY}.pub"));
    std::fs::write(&public, "ssh-ed25519 AAAAC3Nz $(id) `id`\n").unwrap();
    let r = i.run();
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    assert!(!r.stdout.contains("--outpost"), "{}", r.stdout);
    assert!(r.stderr.contains("caretaker_key.pub"), "{}", r.stderr);
    assert!(r.stderr.contains("ed25519"), "{}", r.stderr);
}

/// Outside staging, root runs ssh-keygen and caretaker-on as the garrix user (through
/// runuser) and chowns neither: /etc/garrix and /var/lib/garrix belong to that user, who
/// could plant symlinks there for root to follow.
#[test]
fn key_and_config_are_written_as_the_garrix_user() {
    let t = std::env::temp_dir().join(format!("garrix-install-asuser-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&t);
    let bin = t.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = t.join("log");
    let fake = |name: &str, body: &str| {
        let f = bin.join(name);
        std::fs::write(&f, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    let l = log.display();
    fake(
        "runuser",
        &format!(
            "echo \"runuser $*\" >> {l}\n[ \"$1 $2 $3\" = '-u garrix --' ] || exit 9\nshift 3\nexec \"$@\""
        ),
    );
    fake("chown", &format!("echo \"chown $*\" >> {l}"));
    let etc = t.join("etc");
    std::fs::create_dir_all(&etc).unwrap();
    let cfg = etc.join("garrix.toml");
    let out = Command::new(env!("CARGO_BIN_EXE_garrix"))
        .args(["init", "--starter", "-c"])
        .arg(&cfg)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");

    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let key = t.join("caretaker_key");
    let script = format!(
        "ROOT=; CARETAKER_KEY={key}; ETC={etc}; BIN={exe}; setup_caretaker_key; caretaker_on; \
         rm {key}.pub; setup_caretaker_key",
        key = key.display(),
        etc = etc.display(),
        exe = env!("CARGO_BIN_EXE_garrix"),
    );
    sourced(&[("PATH", &path)], &script);

    let log = std::fs::read_to_string(&log).unwrap();
    assert!(!log.contains("chown"), "{log}");
    assert!(
        log.contains("runuser -u garrix -- ssh-keygen -q -t ed25519"),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "runuser -u garrix -- {} caretaker-on",
            env!("CARGO_BIN_EXE_garrix")
        )),
        "{log}"
    );
    // the .pub rebuilt from a kept key, also as garrix
    assert!(log.contains("ssh-keygen -y"), "{log}");
    assert!(
        log.lines()
            .filter(|l| l.contains("ssh-keygen"))
            .all(|l| l.starts_with("runuser -u garrix -- ")),
        "{log}"
    );
    assert_eq!(mode(&key), 0o600);
    assert_eq!(mode(&key.with_extension("pub")), 0o644);
    assert!(Config::load(&cfg).unwrap().caretaker.enabled);
    let _ = std::fs::remove_dir_all(&t);
}

#[test]
fn uninstall_removes_the_caretaker() {
    let i = Install::new("uninstall");
    let r = i.run();
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    let i = i.args(&["--uninstall"]);
    let r = i.run();
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    assert!(
        r.stdout.contains("systemctl disable --now garrix-model"),
        "{}",
        r.stdout
    );
    assert!(!i.path("/etc/systemd/system/garrix-model.service").exists());
    assert!(!i.path("/usr/local/lib/garrix-llama").exists());
    assert!(!i.path("/usr/local/share/garrix-model").exists());
    assert!(i.path(KEY).exists());
    assert!(i.path("/etc/garrix.env").exists());

    let i = i.args(&["--uninstall", "--purge"]);
    let r = i.run();
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    assert!(!i.path(KEY).exists());
    assert!(!i.path("/etc/garrix.env").exists());
}

// --- /etc/garrix and /var/lib/garrix belong to the garrix user: root never follows a link
// planted there.

const ENV: &str = "etc/garrix.env";

/// The secrets live in root's /etc, not in the garrix user's /etc/garrix: a link planted
/// where they used to be is never followed, only mentioned.
#[test]
fn old_env_link_in_etc_garrix_is_never_touched() {
    let i = Install::new("env-link").args(&[]);
    let r = i.run();
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    let victim = i.path("victim");
    std::fs::write(&victim, "victim\n").unwrap();
    std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::os::unix::fs::symlink(&victim, i.path("etc/garrix/env")).unwrap();

    let r = i.run();
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    assert!(
        r.stderr.contains("secrets now live in /etc/garrix.env"),
        "{}",
        r.stderr
    );
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "victim\n");
    assert_eq!(mode(&victim), 0o644);
    let env = std::fs::read_to_string(i.path(ENV)).unwrap();
    assert!(env.contains("GARRIX_TOKEN="), "{env}");
    assert_eq!(mode(&i.path(ENV)), 0o600);
}

/// The env file with loose permissions is put right, and kept.
#[test]
fn loose_env_mode_is_fixed() {
    let i = Install::new("env-mode").args(&[]);
    assert!(i.run().ok);
    let before = std::fs::read_to_string(i.path(ENV)).unwrap();
    std::fs::set_permissions(i.path(ENV), std::fs::Permissions::from_mode(0o644)).unwrap();
    let r = i.run();
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    assert_eq!(mode(&i.path(ENV)), 0o600);
    assert_eq!(std::fs::read_to_string(i.path(ENV)).unwrap(), before);
}

/// Outside staging: the starter config is written by the garrix user (a dangling link at
/// garrix.toml can't send root's write anywhere), and root chowns only the two directories
/// themselves (-h, never recursive, where a hard link inside would be followed) and the
/// env file in its own /etc.
#[test]
fn setup_config_writes_as_garrix_and_never_through_links() {
    let t = std::env::temp_dir().join(format!("garrix-install-cfg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&t);
    let bin = t.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = t.join("log");
    let fake = |name: &str, body: &str| {
        let f = bin.join(name);
        std::fs::write(&f, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    let l = log.display();
    fake(
        "runuser",
        &format!(
            "echo \"runuser $*\" >> {l}\n[ \"$1 $2 $3\" = '-u garrix --' ] || exit 9\nshift 3\nexec \"$@\""
        ),
    );
    fake("chown", &format!("echo \"chown $*\" >> {l}"));
    let etc = t.join("etc").join("garrix");
    let state = t.join("state");
    std::fs::create_dir_all(&etc).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::os::unix::fs::symlink(t.join("elsewhere.toml"), etc.join("garrix.toml")).unwrap();

    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let script = format!(
        "ROOT=; ETC={etc}; STATE={state}; ENVFILE={envfile}; BIN={exe}; setup_config",
        etc = etc.display(),
        envfile = t.join("garrix.env").display(),
        state = state.display(),
        exe = env!("CARGO_BIN_EXE_garrix"),
    );
    sourced(&[("PATH", &path)], &script);

    let log = std::fs::read_to_string(&log).unwrap();
    assert!(
        log.contains(&format!(
            "runuser -u garrix -- {} init --starter",
            env!("CARGO_BIN_EXE_garrix")
        )),
        "{log}"
    );
    let chowns: Vec<&str> = log.lines().filter(|l| l.starts_with("chown")).collect();
    let env = t.join("garrix.env");
    assert_eq!(
        chowns,
        [
            format!(
                "chown -h garrix:garrix {} {}",
                etc.display(),
                state.display()
            ),
            format!("chown root:root {}", env.display()),
        ],
        "{log}"
    );
    assert!(
        std::fs::read_to_string(&env)
            .unwrap()
            .contains("GARRIX_TOKEN=")
    );
    assert_eq!(mode(&env), 0o600);
    let _ = std::fs::remove_dir_all(&t);
}

/// The garrix user can swap the caretaker's .pub for a FIFO: the installer must not hang
/// reading or writing it.
#[test]
fn fifo_public_key_does_not_hang() {
    let i = Install::new("fifo-pub");
    assert!(i.run().ok);
    let pubkey = i.path(&format!("{KEY}.pub"));
    std::fs::remove_file(&pubkey).unwrap();
    let st = Command::new("mkfifo").arg(&pubkey).status().unwrap();
    assert!(st.success());
    let r = i.run();
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    assert!(r.stderr.contains("isn't a plain file"), "{}", r.stderr);
    assert!(!r.stdout.contains("--outpost"), "{}", r.stdout);
}

// --- A dropped model download goes on where it stopped

/// A source whose first bytes differ from the half download already there: only a resumed
/// download ends with the checksum asked for (a fresh one would get the source's head).
fn resume_source(i: &Install) -> (String, String) {
    let src = i.path("source.gguf");
    std::fs::write(&src, "AAAAAAAA and the rest of the model\n").unwrap();
    let want = i.path("want.gguf");
    std::fs::write(&want, "GGUF fak and the rest of the model\n").unwrap();
    (format!("file://{}", src.display()), sha256(&want))
}

#[test]
fn the_next_run_resumes_a_half_download() {
    let i = Install::new("resume-next");
    let (url, sha) = resume_source(&i);
    let part = i.path(&format!("{MODEL}.part"));
    std::fs::create_dir_all(part.parent().unwrap()).unwrap();
    std::fs::write(&part, "GGUF fak").unwrap();
    let i = i
        .env("GARRIX_MODEL_URL", &url)
        .env("GARRIX_MODEL_SHA256", &sha);
    let r = i.run();
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    assert!(
        r.stdout.contains("Resuming the model download"),
        "{}",
        r.stdout
    );
    assert_eq!(
        std::fs::read_to_string(i.path(MODEL)).unwrap(),
        "GGUF fak and the rest of the model\n"
    );
    assert!(!part.exists());
}

/// PATH with a curl that runs `body` for downloads of the resume source (with `$out` the
/// -o file and `$n` the number of earlier such calls) and is the real curl otherwise.
/// Returns the PATH and the file counting those calls.
fn fake_model_curl(i: &Install, body: &str) -> (String, PathBuf) {
    let bin = i.path("fakebin");
    std::fs::create_dir_all(&bin).unwrap();
    let count = i.path("model-curls");
    let real = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v curl"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let fake = bin.join("curl");
    std::fs::write(
        &fake,
        format!(
            r#"#!/bin/sh
case "$*" in *source.gguf*) ;; *) exec {real} "$@" ;; esac
n=$(cat {count} 2>/dev/null || echo 0); echo $((n + 1)) > {count}
out=; prev=
for a in "$@"; do [ "$prev" = -o ] && out=$a; prev=$a; done
{body}
exec {real} "$@"
"#,
            real = real.trim(),
            count = count.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    (path, count)
}

fn calls(count: &Path) -> usize {
    std::fs::read_to_string(count)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

/// curl stops halfway (exit 18, a dropped connection): the same run goes on from there.
#[test]
fn a_dropped_connection_is_resumed_in_the_same_run() {
    let i = Install::new("resume-drop");
    let (url, sha) = resume_source(&i);
    let (path, count) = fake_model_curl(
        &i,
        r#"if [ "$n" = 0 ]; then printf 'GGUF fak' >> "$out"; exit 18; fi"#,
    );
    let i = i
        .env("GARRIX_MODEL_URL", &url)
        .env("GARRIX_MODEL_SHA256", &sha)
        .env("PATH", &path);
    let r = i.run();
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    assert_eq!(calls(&count), 2);
    assert!(
        r.stdout.contains("Resuming the model download"),
        "{}",
        r.stdout
    );
    assert_eq!(
        std::fs::read_to_string(i.path(MODEL)).unwrap(),
        "GGUF fak and the rest of the model\n"
    );
}

/// An HTTP error (curl 22: a 503, a rate limit) says nothing about the half download: it
/// stays for the next run.
#[test]
fn a_server_error_keeps_the_half_download() {
    let i = Install::new("resume-503");
    let (url, sha) = resume_source(&i);
    let part = i.path(&format!("{MODEL}.part"));
    std::fs::create_dir_all(part.parent().unwrap()).unwrap();
    std::fs::write(&part, "GGUF fak").unwrap();
    let (path, _) = fake_model_curl(&i, "exit 22");
    let i = i
        .env("GARRIX_MODEL_URL", &url)
        .env("GARRIX_MODEL_SHA256", &sha)
        .env("PATH", &path);
    let r = i.run();
    assert!(!r.ok, "{}", r.stdout);
    assert!(r.stderr.contains("is kept in"), "{}", r.stderr);
    assert!(!r.stderr.contains("starting it again"), "{}", r.stderr);
    assert_eq!(std::fs::read_to_string(&part).unwrap(), "GGUF fak");
}

/// A link that drops every few bytes, through something that ignores ranges (curl 33 on
/// every resume): one start from nothing, then it gives up instead of looping forever.
#[test]
fn a_range_ignoring_flaky_link_gives_up() {
    let i = Install::new("resume-spin");
    let (url, sha) = resume_source(&i);
    let part = i.path(&format!("{MODEL}.part"));
    std::fs::create_dir_all(part.parent().unwrap()).unwrap();
    std::fs::write(&part, "GGUF fak").unwrap();
    let (path, count) = fake_model_curl(
        &i,
        r#"if [ -s "$out" ]; then exit 33; fi; printf 'x' >> "$out"; exit 18"#,
    );
    let i = i
        .env("GARRIX_MODEL_URL", &url)
        .env("GARRIX_MODEL_SHA256", &sha)
        .env("PATH", &path);
    let r = i.run();
    assert!(!r.ok, "{}", r.stdout);
    assert!(calls(&count) <= 4, "{} calls", calls(&count));
}

/// Each try gets a little further and drops again: capped at 20 tries a run.
#[test]
fn endless_drops_are_capped() {
    let i = Install::new("resume-cap");
    let (url, sha) = resume_source(&i);
    let (path, count) = fake_model_curl(&i, r#"printf 'x' >> "$out"; exit 18"#);
    let i = i
        .env("GARRIX_MODEL_URL", &url)
        .env("GARRIX_MODEL_SHA256", &sha)
        .env("PATH", &path);
    let r = i.run();
    assert!(!r.ok, "{}", r.stdout);
    assert_eq!(calls(&count), 20);
    assert!(r.stderr.contains("is kept in"), "{}", r.stderr);
    assert!(i.path(&format!("{MODEL}.part")).exists());
}

/// A half download longer than the file it claims to be part of can't be resumed (curl
/// refuses the range): it starts again from nothing instead of failing every run.
#[test]
fn a_half_download_that_cannot_go_on_starts_again() {
    let i = Install::new("resume-restart");
    let part = i.path(&format!("{MODEL}.part"));
    std::fs::create_dir_all(part.parent().unwrap()).unwrap();
    std::fs::write(&part, "much longer than the fake model is").unwrap();
    let r = i.run();
    assert!(r.ok, "{}\n{}", r.stdout, r.stderr);
    assert!(r.stderr.contains("starting it again"), "{}", r.stderr);
    assert_eq!(
        std::fs::read_to_string(i.path(MODEL)).unwrap(),
        "GGUF fake model\n"
    );
}
