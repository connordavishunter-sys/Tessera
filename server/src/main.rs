//! tpkg-server: kiln's package server (`server/FORMAT.md` is the design).
//!
//! ```text
//! tpkg-server init [--state DIR] [--force]       a CA and the server's certificate
//! tpkg-server build [--repo DIR] <recipe.toml>... build packages into DIR/packages/
//! tpkg-server index [--repo DIR]                  write DIR/index from DIR/packages/
//! tpkg-server check <file.tpk>...                 the format's checks
//! tpkg-server serve [--repo DIR] [--state DIR] [--port N] [--bind ADDR]
//! ```
//!
//! The state directory (default `server/state`) holds the CA and the
//! server's key and certificate; the repository (default `build/repo`) the
//! packages and the index. Paths in recipes are relative to the directory
//! the server is run from (kiln's top directory, from make).

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use std::{env, fs, process, thread};

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

type Res<T> = Result<T, String>;

const USAGE: &str = "usage:
  tpkg-server init [--state DIR] [--force]
  tpkg-server build [--repo DIR] <recipe.toml>...
  tpkg-server index [--repo DIR]
  tpkg-server check <file.tpk>...
  tpkg-server serve [--repo DIR] [--state DIR] [--port N] [--bind ADDR]";

struct Opts {
    state: PathBuf,
    repo: PathBuf,
    port: u16,
    bind: String,
    force: bool,
    rest: Vec<String>,
}

fn opts(args: &[String]) -> Res<Opts> {
    let mut o = Opts {
        state: PathBuf::from("server/state"),
        repo: PathBuf::from("build/repo"),
        port: 8443,
        bind: String::from("127.0.0.1"),
        force: false,
        rest: Vec::new(),
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or_else(|| format!("{} needs a value", a));
        match a.as_str() {
            "--state" => o.state = PathBuf::from(val()?),
            "--repo" => o.repo = PathBuf::from(val()?),
            "--port" => o.port = val()?.parse().map_err(|_| "--port needs a number".to_string())?,
            "--bind" => o.bind = val()?,
            "--force" => o.force = true,
            s if s.starts_with("--") => return Err(format!("unknown option {}", s)),
            s => o.rest.push(s.to_string()),
        }
    }
    Ok(o)
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        eprintln!("{}", USAGE);
        process::exit(2);
    };
    let r = opts(&args[1..]).and_then(|o| match cmd.as_str() {
        "init" => init(&o),
        "build" => build(&o),
        "index" => index(&o),
        "check" => check(&o),
        "serve" => serve(&o),
        _ => Err(USAGE.to_string()),
    });
    if let Err(e) = r {
        eprintln!("tpkg-server {}: {}", cmd, e);
        process::exit(1);
    }
}

// ---------------------------------------------------------------------------
// init: the CA and the server's certificate
// ---------------------------------------------------------------------------

fn init(o: &Opts) -> Res<()> {
    let ca_pem = o.state.join("ca.pem");
    if ca_pem.exists() && !o.force {
        println!("tpkg-server: {} exists already (--force makes a new CA)", ca_pem.display());
        return Ok(());
    }
    use rcgen::{BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose};
    let e = |e: rcgen::Error| e.to_string();
    let ca_key = KeyPair::generate().map_err(e)?;
    let mut ca = CertificateParams::new(Vec::<String>::new()).map_err(e)?;
    ca.distinguished_name.push(DnType::CommonName, "kiln tpkg local CA");
    ca.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let ca_cert = ca.self_signed(&ca_key).map_err(e)?;
    // The names the server answers to: the host as kiln sees it in QEMU
    // (10.0.2.2), and as the host itself does.
    let names = vec!["10.0.2.2".to_string(), "127.0.0.1".to_string(), "localhost".to_string()];
    let key = KeyPair::generate().map_err(e)?;
    let mut sp = CertificateParams::new(names.clone()).map_err(e)?;
    sp.distinguished_name.push(DnType::CommonName, "kiln tpkg server");
    sp.is_ca = IsCa::ExplicitNoCa;
    sp.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    sp.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let cert = sp.signed_by(&key, &ca_cert, &ca_key).map_err(e)?;
    fs::create_dir_all(&o.state).map_err(|e| format!("{}: {}", o.state.display(), e))?;
    write_private(&o.state.join("ca.key"), &ca_key.serialize_pem())?;
    write_private(&o.state.join("server.key"), &key.serialize_pem())?;
    fs::write(o.state.join("server.pem"), cert.pem()).map_err(|e| e.to_string())?;
    fs::write(&ca_pem, ca_cert.pem()).map_err(|e| e.to_string())?;
    println!("tpkg-server: made a CA ({}) and a certificate for {}", ca_pem.display(), names.join(", "));
    Ok(())
}

fn write_private(p: &Path, text: &str) -> Res<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(p).map_err(|e| format!("{}: {}", p.display(), e))?;
    f.write_all(text.as_bytes()).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// build: recipes into packages
// ---------------------------------------------------------------------------

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Recipe {
    name: String,
    version: String,
    description: String,
    #[serde(default)]
    depends: Vec<String>,
    #[serde(default)]
    apps: Vec<String>,
    #[serde(default)]
    files: BTreeMap<String, String>,
}

fn build(o: &Opts) -> Res<()> {
    if o.rest.is_empty() {
        return Err("no recipes".into());
    }
    let dir = o.repo.join("packages");
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {}", dir.display(), e))?;
    for path in &o.rest {
        let r = build_one(path, &dir).map_err(|e| format!("{}: {}", path, e))?;
        println!("tpkg-server: built {}", r);
    }
    Ok(())
}

fn build_one(path: &str, dir: &Path) -> Res<String> {
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let r: Recipe = toml::from_str(&text).map_err(|e| e.to_string())?;
    let mut m = format!("name: {}\nversion: {}\ndescription: {}\n", r.name, r.version, r.description);
    if !r.depends.is_empty() {
        m += &format!("depends: {}\n", r.depends.join(", "));
    }
    for a in &r.apps {
        m += &format!("app: {}\n", a);
    }
    let meta = tpk::Meta::parse(&m).map_err(|e| e.0)?;
    let mut files = Vec::new();
    for (to, from) in &r.files {
        let data = fs::read(from).map_err(|e| format!("{}: {}", from, e))?;
        let kind = if to.starts_with("bin/") { tpk::KIND_PROGRAM } else { tpk::KIND_DATA };
        files.push(tpk::NewFile { path: to.clone(), kind, data });
    }
    let n = files.len();
    let b = tpk::write(&meta, files).map_err(|e| e.0)?;
    let out = dir.join(meta.file_name());
    fs::write(&out, &b).map_err(|e| format!("{}: {}", out.display(), e))?;
    Ok(format!("{} ({} files, {} bytes)", out.display(), n, b.len()))
}

// ---------------------------------------------------------------------------
// index, check
// ---------------------------------------------------------------------------

fn index(o: &Opts) -> Res<()> {
    let dir = o.repo.join("packages");
    let mut names: Vec<PathBuf> = fs::read_dir(&dir)
        .map_err(|e| format!("{}: {}", dir.display(), e))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "tpk"))
        .collect();
    names.sort();
    let mut offers = Vec::new();
    for p in &names {
        let b = fs::read(p).map_err(|e| format!("{}: {}", p.display(), e))?;
        let pkg = tpk::read(&b).map_err(|e| format!("{}: {}", p.display(), e))?;
        let file = format!("packages/{}", p.file_name().unwrap().to_string_lossy());
        if file != format!("packages/{}", pkg.meta.file_name()) {
            return Err(format!("{}: should be called {}", p.display(), pkg.meta.file_name()));
        }
        let asks = tpk::asks(&pkg.files);
        offers.push(tpk::Offer { meta: pkg.meta, file, size: b.len() as u64, sha256: pkg.sha256, asks });
    }
    offers.sort_by(|a, b| (&a.meta.name, a.meta.version).cmp(&(&b.meta.name, b.meta.version)));
    let text = tpk::write_index(&offers);
    tpk::read_index(&text).map_err(|e| e.0)?;
    let out = o.repo.join("index");
    fs::write(&out, text).map_err(|e| e.to_string())?;
    println!("tpkg-server: {} with {} packages", out.display(), offers.len());
    Ok(())
}

fn check(o: &Opts) -> Res<()> {
    for p in &o.rest {
        let b = fs::read(p).map_err(|e| format!("{}: {}", p, e))?;
        let pkg = tpk::read(&b).map_err(|e| format!("{}: {}", p, e))?;
        println!("{}: ok: {} {}, {} files", p, pkg.meta.name, pkg.meta.version, pkg.files.len());
        for f in &pkg.files {
            println!("  {:8} {}", f.data.len(), f.path);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// serve
// ---------------------------------------------------------------------------

fn serve(o: &Opts) -> Res<()> {
    let certs: Vec<CertificateDer> = CertificateDer::pem_file_iter(o.state.join("server.pem"))
        .and_then(|i| i.collect::<Result<_, _>>())
        .map_err(|e| format!("{}/server.pem: {:?} (run tpkg-server init)", o.state.display(), e))?;
    let key = PrivateKeyDer::from_pem_file(o.state.join("server.key")).map_err(|e| format!("{}/server.key: {:?}", o.state.display(), e))?;
    // ring has no post-quantum key exchange, hence rustls's deprecation;
    // kiln's client (fetch, tpkg) uses ring too.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| e.to_string())?;
    let config = Arc::new(config);
    if !o.repo.join("index").exists() {
        return Err(format!("{}/index doesn't exist (run tpkg-server index)", o.repo.display()));
    }
    let listener = TcpListener::bind((o.bind.as_str(), o.port)).map_err(|e| format!("{}:{}: {}", o.bind, o.port, e))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    // Tests read this line for the port (--port 0 picks a free one).
    println!("tpkg-server: serving {} on https://{}:{} (from kiln in QEMU: https://10.0.2.2:{})", o.repo.display(), o.bind, port, port);
    std::io::stdout().flush().ok();
    let repo = Arc::new(o.repo.clone());
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let (config, repo) = (config.clone(), repo.clone());
        thread::spawn(move || {
            let peer = stream.peer_addr().map(|a| a.to_string()).unwrap_or_default();
            match answer(stream, config, &repo) {
                Ok(line) => println!("{} {}", peer, line),
                Err(e) => println!("{} failed: {}", peer, e),
            }
        });
    }
    Ok(())
}

/// One request on one connection.
fn answer(stream: TcpStream, config: Arc<rustls::ServerConfig>, repo: &Path) -> Res<String> {
    stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
    let conn = rustls::ServerConnection::new(config).map_err(|e| e.to_string())?;
    let mut tls = rustls::StreamOwned::new(conn, stream);
    let mut reader = BufReader::new(&mut tls);
    let mut request = String::new();
    reader.read_line(&mut request).map_err(|e| e.to_string())?;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).map_err(|e| e.to_string())? == 0 || h == "\r\n" || h == "\n" {
            break;
        }
        if h.len() > 8192 {
            return Err("a header line is too long".into());
        }
    }
    drop(reader);
    let request = request.trim_end().to_string();
    let mut parts = request.split(' ');
    let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let (status, body) = if method != "GET" {
        ("405 Method Not Allowed", b"only GET\n".to_vec())
    } else {
        match file_for(repo, path).and_then(|p| fs::read(p).ok()) {
            Some(b) => ("200 OK", b),
            None => ("404 Not Found", b"no such file\n".to_vec()),
        }
    };
    let head = format!(
        "HTTP/1.1 {}\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
        status,
        body.len()
    );
    tls.write_all(head.as_bytes()).and_then(|_| tls.write_all(&body)).map_err(|e| e.to_string())?;
    tls.conn.send_close_notify();
    tls.flush().map_err(|e| e.to_string())?;
    // Let the client read everything before the socket closes.
    let mut sink = [0u8; 64];
    let _ = tls.sock.set_read_timeout(Some(Duration::from_millis(200)));
    let _ = tls.read(&mut sink);
    Ok(format!("\"{}\" {} {}", request, &status[..3], body.len()))
}

/// The repository file a request names: `/index`, or a package.
fn file_for(repo: &Path, path: &str) -> Option<PathBuf> {
    if path == "/index" {
        return Some(repo.join("index"));
    }
    let name = path.strip_prefix("/packages/")?;
    let ok = name.ends_with(".tpk") && !name.starts_with('.') && name.bytes().all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c));
    ok.then(|| repo.join("packages").join(name))
}
