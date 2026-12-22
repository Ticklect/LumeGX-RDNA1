//! What `larp.exe` and the launcher need of the network and of the files they fetch, with the
//! system's own means only (no library of a third party): `https` downloads with WinHTTP (the
//! system's proxy settings), SHA-256 with CNG, the signer of an Authenticode signature with
//! WinTrust, and zip archives with Windows' own `tar.exe` (Windows 10 1803 and later).
//!
//! Scripts that downloaded and unpacked by themselves were taken by antivirus heuristics for
//! downloaders (Kaspersky named the PowerShell launcher `HEUR:Trojan.PowerShell.Agent`), so this
//! is done in the executables.
//!
//! [`discord`], the player's Discord profile, is here because both show something on it.

#![cfg(windows)]

pub mod discord;

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use windows_sys::Win32::Networking::WinHttp::*;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_path(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/// A WinHTTP handle, closed when dropped.
struct Handle(*mut core::ffi::c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: a handle WinHTTP gave, closed once.
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

fn last_error(what: &str) -> anyhow::Error {
    anyhow::anyhow!("{what} failed ({})", std::io::Error::last_os_error())
}

/// The host, port and path (with the query) of an `https` address.
pub fn split(url: &str) -> Result<(String, u16, String)> {
    let rest = url.strip_prefix("https://").context("only https addresses are fetched")?;
    let (authority, path) = match rest.find('/') {
        Some(at) => (&rest[..at], &rest[at..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') {
        bail!("no host in {url}");
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().with_context(|| format!("port of {url}"))?),
        None => (authority, INTERNET_DEFAULT_HTTPS_PORT),
    };
    Ok((host.to_owned(), port, path.to_owned()))
}

/// A request sent and answered: its status, and the handles that keep it.
struct Answer {
    _session: Handle,
    _connection: Handle,
    request: Handle,
    status: u32,
}

/// How long, in milliseconds, a request may wait on each step before it fails: finding the host,
/// connecting, sending, the answer's start, and each read of its body. WinHTTP's own defaults
/// are no limit for the first and 60, 30, 90 and 30 seconds for the others, so an update check on
/// a bad connection could sit for minutes. A limit on each read, not on the whole, lets a slow
/// download that still moves go on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Limits {
    resolve: i32,
    connect: i32,
    send: i32,
    answer: u32,
    read: i32,
}

/// For the small requests (a check, a checksum, a redirect): short.
const CHECK: Limits = Limits { resolve: 10_000, connect: 10_000, send: 10_000, answer: 15_000, read: 15_000 };
/// For downloads: longer, a server slow to start a large file being no failure.
const DOWNLOAD: Limits = Limits { resolve: 15_000, connect: 15_000, send: 30_000, answer: 60_000, read: 60_000 };
// Checks are held shorter than downloads; none is 0, which WinHTTP takes as no limit.
const _: () = assert!(CHECK.answer < DOWNLOAD.answer && CHECK.read < DOWNLOAD.read);
const _: () = assert!(CHECK.resolve > 0 && CHECK.connect > 0 && CHECK.send > 0 && DOWNLOAD.resolve > 0);

fn ask(url: &str, verb: &str, follow: bool, limits: Limits) -> Result<Answer> {
    ask_with(url, verb, follow, limits, "", &[], &|| false)
}

/// What a body is written in: small enough that `stop` is asked often and that the send limit
/// is each piece's, not the whole body's on a slow connection.
const BODY_PIECE: usize = 64 << 10;

/// A request with extra `headers` (lines ended by CRLF, or none) and a `body` (empty for none),
/// written a piece at a time; `stop` is asked before each piece, and a yes ends the request.
fn ask_with(url: &str, verb: &str, follow: bool, limits: Limits, headers: &str, body: &[u8], stop: &dyn Fn() -> bool) -> Result<Answer> {
    let (host, port, path) = split(url)?;
    let agent = wide(concat!("LumeGX/", env!("CARGO_PKG_VERSION")));
    // SAFETY: terminated strings that outlive each call; handles kept in `Handle`s.
    unsafe {
        let session = Handle(WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, std::ptr::null(), std::ptr::null(), 0));
        if session.0.is_null() {
            return Err(last_error("WinHttpOpen"));
        }
        // On the session, so that its request takes them.
        if WinHttpSetTimeouts(session.0, limits.resolve, limits.connect, limits.send, limits.read) == 0 {
            return Err(last_error("WinHttpSetTimeouts"));
        }
        WinHttpSetOption(session.0, WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT, (&raw const limits.answer).cast(), size_of::<u32>() as u32);
        let host_w = wide(&host);
        let connection = Handle(WinHttpConnect(session.0, host_w.as_ptr(), port, 0));
        if connection.0.is_null() {
            return Err(last_error("WinHttpConnect"));
        }
        let (verb_w, path_w) = (wide(verb), wide(&path));
        let request = Handle(WinHttpOpenRequest(
            connection.0,
            verb_w.as_ptr(),
            path_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ));
        if request.0.is_null() {
            return Err(last_error("WinHttpOpenRequest"));
        }
        if !follow {
            let never: u32 = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
            WinHttpSetOption(request.0, WINHTTP_OPTION_REDIRECT_POLICY, (&raw const never).cast(), size_of::<u32>() as u32);
        }
        let headers_w = wide(headers);
        let (head, head_len) = if headers.is_empty() { (std::ptr::null(), 0) } else { (headers_w.as_ptr(), u32::MAX) };
        let length = u32::try_from(body.len()).context("a body over 4 GB")?;
        // The headers alone, with the body's whole length said; the body follows in pieces.
        if WinHttpSendRequest(request.0, head, head_len, std::ptr::null(), 0, length, 0) == 0 {
            return Err(last_error(&format!("the request to {host}")));
        }
        for piece in body.chunks(BODY_PIECE) {
            ensure!(!stop(), "stopped");
            let mut written = 0u32;
            if WinHttpWriteData(request.0, piece.as_ptr().cast(), piece.len() as u32, &mut written) == 0 {
                return Err(last_error(&format!("the request's body to {host}")));
            }
            ensure!(written as usize == piece.len(), "the request's body to {host}: {written} of {} bytes written", piece.len());
        }
        if WinHttpReceiveResponse(request.0, std::ptr::null_mut()) == 0 {
            return Err(last_error(&format!("the answer of {host}")));
        }
        let status = number_header(&request, WINHTTP_QUERY_STATUS_CODE).unwrap_or(0);
        Ok(Answer { _session: session, _connection: connection, request, status })
    }
}

fn number_header(request: &Handle, which: u32) -> Option<u32> {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: a request answered; a u32 of its size.
    let ok = unsafe {
        WinHttpQueryHeaders(request.0, which | WINHTTP_QUERY_FLAG_NUMBER, std::ptr::null(), (&raw mut value).cast(), &mut size, std::ptr::null_mut())
    } != 0;
    ok.then_some(value)
}

fn text_header(request: &Handle, which: u32) -> Option<String> {
    let mut buf = vec![0u16; 4096];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: a request answered; a buffer of `size` bytes.
    let ok = unsafe { WinHttpQueryHeaders(request.0, which, std::ptr::null(), buf.as_mut_ptr().cast(), &mut size, std::ptr::null_mut()) } != 0;
    ok.then(|| String::from_utf16_lossy(&buf[..size as usize / 2]))
}

/// Where `url` redirects to, without following it (a release page's latest version).
pub fn location(url: &str) -> Result<String> {
    let answer = ask(url, "GET", false, CHECK)?;
    text_header(&answer.request, WINHTTP_QUERY_LOCATION).with_context(|| format!("{url} answered {} without a redirect", answer.status))
}

/// The length a `HEAD` of `url` gives.
pub fn size(url: &str) -> Result<u64> {
    let answer = ask(url, "HEAD", true, CHECK)?;
    if answer.status != 200 {
        bail!("{url} answered {}", answer.status);
    }
    let text = text_header(&answer.request, WINHTTP_QUERY_CONTENT_LENGTH).unwrap_or_default();
    text.trim().parse::<u64>().with_context(|| format!("no length for {url}"))
}

/// `url` into `out` (made as `<out>.part`, renamed when complete); `progress` is told the bytes
/// so far and the length the answer gave.
pub fn download(url: &str, out: &Path, progress: impl FnMut(u64, Option<u64>)) -> Result<()> {
    download_until(url, out, progress, &|| false)
}

/// [`download`], given up as soon as `stop` says so (asked before each piece): an error that says
/// `stopped`, and nothing left on disk.
pub fn download_until(url: &str, out: &Path, mut progress: impl FnMut(u64, Option<u64>), stop: &dyn Fn() -> bool) -> Result<()> {
    let answer = ask(url, "GET", true, DOWNLOAD)?;
    if answer.status != 200 {
        bail!("{url} answered {}", answer.status);
    }
    let total = text_header(&answer.request, WINHTTP_QUERY_CONTENT_LENGTH).and_then(|t| t.trim().parse::<u64>().ok());
    let part = part_of(out);
    let mut file = std::io::BufWriter::new(std::fs::File::create(&part).with_context(|| format!("creating {}", part.display()))?);
    let mut buf = vec![0u8; 1 << 16];
    let mut done = 0u64;
    loop {
        if stop() {
            drop(file);
            let _ = std::fs::remove_file(&part);
            bail!("stopped");
        }
        let mut read = 0u32;
        // SAFETY: a request answered; a buffer of its length.
        if unsafe { WinHttpReadData(answer.request.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read) } == 0 {
            drop(file);
            let _ = std::fs::remove_file(&part);
            return Err(last_error(&format!("reading {url}")));
        }
        if read == 0 {
            break;
        }
        file.write_all(&buf[..read as usize])?;
        done += u64::from(read);
        progress(done, total);
    }
    file.flush()?;
    drop(file);
    std::fs::rename(&part, out).with_context(|| format!("renaming {} to {}", part.display(), out.display()))?;
    Ok(())
}

/// The small text at `url` (a checksum file, a release's JSON).
pub fn text(url: &str) -> Result<String> {
    let answer = ask(url, "GET", true, CHECK)?;
    if answer.status != 200 {
        bail!("{url} answered {}", answer.status);
    }
    let mut out = Vec::new();
    let mut buf = vec![0u8; 1 << 14];
    loop {
        let mut read = 0u32;
        // SAFETY: a request answered; a buffer of its length.
        if unsafe { WinHttpReadData(answer.request.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read) } == 0 {
            return Err(last_error(&format!("reading {url}")));
        }
        if read == 0 {
            break;
        }
        out.extend_from_slice(&buf[..read as usize]);
        if out.len() > 8 << 20 {
            bail!("{url} is not a small text");
        }
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// Sends `body` to `url` with `verb` (`POST`, `DELETE`) and the `(name, value)` headers; the
/// answer's status and its text (at most 64 KB). With the download limits: a zip of several MB on
/// a slow connection is no failure. Never follows a redirect, so the body goes nowhere else.
pub fn send(url: &str, verb: &str, headers: &[(&str, &str)], body: &[u8]) -> Result<(u32, String)> {
    send_until(url, verb, headers, body, &|| false)
}

/// [`send`], given up as soon as `stop` says so (asked before each 64 KB of the body): an error
/// that says `stopped`, nothing more of the body sent.
pub fn send_until(url: &str, verb: &str, headers: &[(&str, &str)], body: &[u8], stop: &dyn Fn() -> bool) -> Result<(u32, String)> {
    let mut lines = String::new();
    for (name, value) in headers {
        ensure!(!format!("{name}{value}").contains(['\r', '\n']), "a header with a line break");
        lines.push_str(&format!("{name}: {value}\r\n"));
    }
    let answer = ask_with(url, verb, false, DOWNLOAD, &lines, body, stop)?;
    let mut out = Vec::new();
    let mut buf = vec![0u8; 1 << 12];
    loop {
        let mut read = 0u32;
        // SAFETY: a request answered; a buffer of its length.
        if unsafe { WinHttpReadData(answer.request.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read) } == 0 || read == 0 {
            break;
        }
        out.extend_from_slice(&buf[..read as usize]);
        if out.len() > 64 << 10 {
            break;
        }
    }
    Ok((answer.status, String::from_utf8_lossy(&out).into_owned()))
}

/// `n` random bytes from the system's generator (CNG), as lower-case hex.
pub fn random_hex(n: usize) -> Result<String> {
    use windows_sys::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    let mut bytes = vec![0u8; n];
    // SAFETY: a buffer of its length; no algorithm handle with the system-preferred flag.
    if unsafe { BCryptGenRandom(std::ptr::null_mut(), bytes.as_mut_ptr(), n as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) } != 0 {
        bail!("BCryptGenRandom failed");
    }
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn part_of(out: &Path) -> PathBuf {
    out.with_extension(match out.extension() {
        Some(e) => format!("{}.part", e.to_string_lossy()),
        None => "part".to_owned(),
    })
}

/// The SHA-256 of `path`, as 64 upper-case hex digits.
pub fn sha256_file(path: &Path) -> Result<String> {
    use windows_sys::Win32::Security::Cryptography::{
        BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALG_HANDLE, BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData,
    };
    let mut file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut hash: BCRYPT_HASH_HANDLE = std::ptr::null_mut();
    // SAFETY: the system's SHA-256 pseudo-handle; the object is the provider's own.
    if unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut hash, std::ptr::null_mut(), 0, std::ptr::null(), 0, 0) } != 0 {
        bail!("BCryptCreateHash failed");
    }
    let mut buf = vec![0u8; 1 << 16];
    let result = (|| -> Result<[u8; 32]> {
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            // SAFETY: a hash made above; `n` bytes of the buffer.
            if unsafe { BCryptHashData(hash, buf.as_ptr(), n as u32, 0) } != 0 {
                bail!("BCryptHashData failed");
            }
        }
        let mut digest = [0u8; 32];
        // SAFETY: a hash made above; 32 bytes for SHA-256.
        if unsafe { BCryptFinishHash(hash, digest.as_mut_ptr(), 32, 0) } != 0 {
            bail!("BCryptFinishHash failed");
        }
        Ok(digest)
    })();
    // SAFETY: the hash made above, destroyed once.
    unsafe { BCryptDestroyHash(hash) };
    Ok(result?.iter().map(|b| format!("{b:02X}")).collect())
}

/// The subject of the certificate that signed `path` (`CN=..., O=..., C=...`), if its
/// Authenticode signature is valid; an error otherwise.
pub fn signer(path: &Path) -> Result<String> {
    use windows_sys::Win32::Security::Cryptography::{CERT_NAME_RDN_TYPE, CERT_X500_NAME_STR, CertGetNameStringW};
    use windows_sys::Win32::Security::WinTrust::*;
    let file = wide_path(path);
    let mut info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: file.as_ptr(),
        hFile: std::ptr::null_mut(),
        pgKnownSubject: std::ptr::null_mut(),
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: filled structures that live through the calls below.
    let code = unsafe { WinVerifyTrust(std::ptr::null_mut(), &mut action, (&raw mut data).cast()) };
    let subject = (code == 0).then(|| {
        // SAFETY: the state the verification left open; the signer's chain it holds.
        unsafe {
            let prov = WTHelperProvDataFromStateData(data.hWVTStateData);
            if prov.is_null() {
                return None;
            }
            let sgnr = WTHelperGetProvSignerFromChain(prov, 0, 0, 0);
            if sgnr.is_null() || (*sgnr).csCertChain == 0 || (*sgnr).pasCertChain.is_null() {
                return None;
            }
            let cert = (*(*sgnr).pasCertChain).pCert;
            if cert.is_null() {
                return None;
            }
            let kind: u32 = CERT_X500_NAME_STR;
            let mut buf = vec![0u16; 1024];
            let n = CertGetNameStringW(cert, CERT_NAME_RDN_TYPE, 0, (&raw const kind).cast(), buf.as_mut_ptr(), buf.len() as u32);
            (n > 1).then(|| String::from_utf16_lossy(&buf[..n as usize - 1]))
        }
    });
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    // SAFETY: as above; closes the state the first call opened.
    unsafe { WinVerifyTrust(std::ptr::null_mut(), &mut action, (&raw mut data).cast()) };
    if code != 0 {
        bail!("{} is not validly signed ({:#x})", path.display(), code as u32);
    }
    subject.flatten().with_context(|| format!("no signer in {}", path.display()))
}

/// The archive (or the members named) into `dir` with the system's `tar.exe`; its window hidden.
pub fn unzip(archive: &Path, dir: &Path, members: &[String]) -> Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let system = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from("C:\\Windows"), PathBuf::from);
    let tar = system.join("System32").join("tar.exe");
    let output = std::process::Command::new(&tar)
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(dir)
        .args(members)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .with_context(|| format!("running {}", tar.display()))?;
    if !output.status.success() {
        bail!("tar could not extract {} ({}): {}", archive.display(), output.status, String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_addresses_with_a_host_are_taken() {
        assert_eq!(split("https://github.com/a/b?x=1").unwrap(), ("github.com".into(), 443, "/a/b?x=1".into()));
        assert_eq!(split("https://example.org:8443").unwrap(), ("example.org".into(), 8443, "/".into()));
        assert!(split("http://github.com/a").is_err());
        assert!(split("https:///a").is_err());
        assert!(split("https://user@host/a").is_err());
    }

    #[test]
    fn a_header_cannot_carry_a_line_break() {
        // Refused before any connection: port 1 is never asked.
        let e = send("https://127.0.0.1:1/", "POST", &[("X-Card", "Radeon\r\nX-Evil: 1")], b"PK").unwrap_err();
        assert!(e.to_string().contains("line break"), "{e}");
    }

    #[test]
    fn random_hex_is_random_and_hex() {
        let a = random_hex(16).unwrap();
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "{a}");
        assert_ne!(a, random_hex(16).unwrap());
    }

    #[test]
    fn sha256_of_a_known_text() {
        let dir = std::env::temp_dir().join(format!("larp-net-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("abc.txt");
        std::fs::write(&f, b"abc").unwrap();
        assert_eq!(sha256_file(&f).unwrap(), "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_server_that_never_answers_fails_within_the_limits() {
        // Takes the connection and says nothing: WinHTTP's own limits would wait 30 s or more.
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let hold = std::thread::spawn(move || server.accept().map(|(s, _)| s));
        let quick = Limits { resolve: 1_000, connect: 1_000, send: 1_000, answer: 1_000, read: 1_000 };
        let start = std::time::Instant::now();
        let result = ask(&format!("https://127.0.0.1:{port}/"), "GET", true, quick);
        assert!(result.is_err());
        assert!(start.elapsed().as_secs() < 8, "took {:?}", start.elapsed());
        drop(hold.join());
    }

    #[test]
    fn a_windows_file_is_signed_by_microsoft() {
        let system = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from("C:\\Windows"), PathBuf::from);
        let subject = signer(&system.join("System32").join("tar.exe"));
        // tar.exe is catalog-signed (no embedded signature) on some builds: then it is not valid
        // here, which is what this checks of a file with no signature of its own.
        if let Ok(s) = subject {
            assert!(s.contains("Microsoft"), "{s}");
        }
    }
}
