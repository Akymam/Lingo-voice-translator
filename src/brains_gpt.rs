//! GPT through the official Codex program on this computer. The person signs in on OpenAI's own page, Codex keeps the sign-in, this app never sees it.
use super::*;
use crossbeam_channel::{Receiver, RecvTimeoutError, unbounded};
use std::{io::{Read, Write}, sync::Mutex, path::Path, process::{Child, ChildStdin, Stdio}};

/// A hidden helper program that talks in JSON lines.
pub struct Pipe { p: Child, i: ChildStdin, rx: Receiver<String>, err: Arc<Mutex<String>> }
impl Pipe {
    /// `without`: variables that begin so are not passed on.
    pub fn new(exe: &Path, args: &[&str], dir: &Path, env: &[(&str, String)], without: &[&str]) -> Out<Pipe> {
        fs::create_dir_all(dir).map_err(bad)?; let mut c = Command::new(exe); c.args(args).current_dir(dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).creation_flags(0x0800_0000);
        for (k, _) in std::env::vars() { if without.iter().any(|w| k.starts_with(w)) { c.env_remove(k); } }
        for (k, v) in env { c.env(k, v); }
        let mut p = c.spawn().map_err(|e| Fail::Other(format!("не запустилось: {} {e}", exe.file_name().unwrap_or_default().to_string_lossy())))?; crate::child::guard(&p);
        let (tx, rx) = unbounded(); let o = p.stdout.take().unwrap(); std::thread::spawn(move || for l in BufReader::new(o).lines() { match l { Ok(l) => if tx.send(l).is_err() { return }, Err(_) => return } });
        let err = Arc::new(Mutex::new(String::new())); let (e, mut r) = (err.clone(), p.stderr.take().unwrap()); std::thread::spawn(move || { let mut b = [0; 1024]; while let Ok(n) = r.read(&mut b) { if n == 0 { return } let mut s = lock(&e); if s.len() < 6000 { s.push_str(&String::from_utf8_lossy(&b[..n])) } } });
        Ok(Pipe { i: p.stdin.take().unwrap(), p, rx, err })
    }
    pub fn alive(&mut self) -> bool { matches!(self.p.try_wait(), Ok(None)) }
    pub fn write(&mut self, v: &Value) -> Out<()> { self.i.write_all(format!("{v}\n").as_bytes()).and_then(|_| self.i.flush()).map_err(bad) }
    fn line(&self, s: &Stop) -> Out<Option<String>> { loop { s.check()?; match self.rx.recv_timeout(Duration::from_millis(100)) { Ok(l) => return Ok(Some(l)), Err(RecvTimeoutError::Disconnected) => return Ok(None), Err(_) => {} } } }
    pub fn read(&self, s: &Stop) -> Out<Value> { loop { match self.line(s)? { None => { std::thread::sleep(Duration::from_millis(100)); return Err(Fail::Other(format!("программа закрылась. {}", lock(&self.err).trim()))); } Some(l) => if l.starts_with('{') && let Ok(v) = serde_json::from_str(&l) { return Ok(v) } } } }
    /// Waits for its end: did it go well, and all it said.
    pub fn end(mut self, s: &Stop) -> Out<(bool, String)> { let mut t = String::new(); while let Some(l) = self.line(s)? { t += &l; t.push('\n') } loop { s.check()?; if let Ok(Some(c)) = self.p.try_wait() { return Ok((c.success(), t)); } std::thread::sleep(Duration::from_millis(50)) } }
}
impl Drop for Pipe { fn drop(&mut self) { if self.alive() { let _ = Command::new("taskkill").args(["/F", "/T", "/PID", &self.p.id().to_string()]).creation_flags(0x0800_0000).stdout(Stdio::null()).stderr(Stdio::null()).status(); let _ = self.p.kill(); } let _ = self.p.wait(); } }

pub fn env_dir(k: &str) -> PathBuf { PathBuf::from(var(k).unwrap_or_default()) }
pub fn on_path(name: &str) -> Vec<PathBuf> { var("PATH").unwrap_or_default().split(';').filter(|d| !d.trim().is_empty()).map(|d| Path::new(d.trim()).join(name)).collect() }
pub fn newest(all: Vec<PathBuf>) -> Option<PathBuf> { all.into_iter().filter(|f| f.is_file()).max_by_key(|f| f.metadata().and_then(|m| m.modified()).ok()) }

// ---- GPT through the official Codex program and the person's own ChatGPT subscription ----

const GPT: [&str; 5] = ["gpt-6.2-sol", "gpt-6.1-sol", "gpt-6.1-terra", "gpt-6-sol", "gpt-6-luna"]; // quick ones first; otherwise the account's own default
pub struct Gpt { p: Option<Pipe>, n: i64, thread: String, model: String, used: String, share: f64 }
impl Gpt {
    pub fn new() -> Self { Gpt { p: None, n: 0, thread: String::new(), model: String::new(), used: String::new(), share: 0.0 } }
    fn exe() -> Out<PathBuf> {
        let k = r"HKCU\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";
        for l in registry(k, &["/f", "OpenAI.Codex_", "/k"]).lines().filter(|l| l.contains("OpenAI.Codex_")) {
            if let Some(d) = registry(l.trim(), &["/v", "PackageRootFolder"]).lines().find_map(|l| l.split_once("REG_SZ").map(|x| x.1.trim().to_string())) { let f = Path::new(&d).join(r"app\resources\codex.exe"); if f.exists() { return Ok(f); } }
        }
        let mut all: Vec<PathBuf> = fs::read_dir(env_dir("LOCALAPPDATA").join(r"OpenAI\Codex\bin")).map(|l| l.flatten().map(|d| d.path().join("codex.exe")).collect()).unwrap_or_default();
        all.extend(on_path("codex.exe")); newest(all).ok_or(Fail::Other("Не нашёл Codex. Установи программу Codex от OpenAI и попробуй ещё раз".into()))
    }
    fn trouble(t: &str, info: &str) -> Fail { let (l, i) = (t.to_lowercase(), info.to_lowercase()); if i.contains("usagelimit") || l.contains("usage limit") { Fail::Limit("У GPT закончился лимит подписки".into()) } else if i.contains("unauthorized") { Fail::SignIn("Вход в ChatGPT закончился, подключи его ещё раз".into()) } else { Fail::Other(t.into()) } }
    fn call(&mut self, method: &str, args: Value, s: &Stop) -> Out<Value> {
        self.n += 1; let n = self.n; let p = self.p.as_mut().ok_or(Fail::Other("Codex закрылся".into()))?; p.write(&json!({"method": method, "id": n, "params": args}))?;
        loop { let mut o = p.read(s)?; if !o["method"].is_null() || o["id"] != n { continue } if !o["error"].is_null() { return Err(Self::trouble(o["error"]["message"].as_str().unwrap_or("GPT не ответил"), "")); } return Ok(o["result"].take()); }
    }
    fn launch(&mut self, s: &Stop) -> Out<()> {
        self.p = None; self.p = Some(Pipe::new(&Self::exe()?, &["app-server", "-c", "mcp_servers={}", "-c", "plugins={}", "-c", "web_search=\"disabled\"", "-c", "project_doc_max_bytes=0", "-c", "features.shell_tool=false", "-c", "features.apps=false", "-c", "features.multi_agent=false", "-c", "history.persistence=\"none\""], &HOME.join("gpt"), &[], &[])?);
        self.call("initialize", json!({"clientInfo": {"name": "lingo", "title": "Lingo", "version": env!("CARGO_PKG_VERSION")}}), s)?; self.p.as_mut().unwrap().write(&json!({"method": "initialized", "params": {}}))
    }
    fn alive(&mut self) -> bool { self.p.as_mut().is_some_and(Pipe::alive) }
}
impl Brain for Gpt {
    fn name(&self) -> &'static str { "GPT" }
    fn used(&self) -> String { self.used.clone() }
    fn share(&self) -> f64 { self.share }
    fn start(&mut self, rules: &str, s: &Stop) -> Out<()> {
        if !self.alive() { self.launch(s)? }
        if self.call("account/read", json!({"refreshToken": false}), s)?["account"].is_null() { return Err(Fail::SignIn("Нужно один раз войти в ChatGPT".into())); }
        let have = self.call("model/list", json!({"limit": 50}), s)?["data"].take(); let have = have.as_array().cloned().unwrap_or_default(); let has = |m: &str| have.iter().any(|x| x["id"] == m); let mut used = 0; self.used.clear();
        match self.call("account/rateLimits/read", json!({}), s) {
            Ok(r) => { let l = &r["rateLimits"]; let of = |k: &str| l[k]["usedPercent"].as_f64().unwrap_or(0.0) as i64; used = of("primary").max(of("secondary")); if !l["secondary"].is_null() { self.used = format!("недельный лимит израсходован на {}%", of("secondary")) } }
            Err(e @ (Fail::Stopped | Fail::Slow)) => return Err(e), Err(e) => { log(format!("GPT limits: {}", e.text("GPT"))); if !self.alive() { return Err(e); } }
        }
        self.model = if used >= 70 && has("gpt-6-luna") { "gpt-6-luna".into() } // little is left: the model that spends least
            else { var("LT_GPT").or_else(|| GPT.iter().find(|m| has(m)).map(|m| m.to_string())).or_else(|| have.iter().find(|m| m["isDefault"] == true).and_then(|m| m["id"].as_str().map(String::from))).unwrap_or_default() };
        self.fresh(rules, s)
    }
    fn sign_in(&mut self, s: &Stop) -> Out<()> {
        if !self.alive() { self.launch(s)? } let r = self.call("account/login/start", json!({"type": "chatgpt"}), s)?; open_page(r["authUrl"].as_str().ok_or(Fail::Other("Codex не дал страницу входа".into()))?).map_err(bad)?;
        loop { let o = self.p.as_ref().unwrap().read(s)?; if o["method"] == "account/login/completed" { return if o["params"]["success"] == true { Ok(()) } else { Err(Fail::Other("Вход в ChatGPT не завершён".into())) } } }
    }
    fn sign_out(&mut self) -> Out<()> { self.p = None; Ok(()) } // the sign-in belongs to the Codex app, it is not ours to end
    fn fresh(&mut self, rules: &str, s: &Stop) -> Out<()> {
        if !self.alive() { self.launch(s)? }
        let mut a = json!({"cwd": HOME.join("gpt"), "approvalPolicy": "never", "sandbox": "read-only", "ephemeral": true, "baseInstructions": rules}); if !self.model.is_empty() { a["model"] = json!(self.model) }
        self.thread = self.call("thread/start", a, s)?["thread"]["id"].as_str().ok_or(Fail::Other("Codex не начал разговор".into()))?.into(); Ok(())
    }
    fn say(&mut self, text: &str, rules: &str, so_far: &mut dyn FnMut(&str), s: &Stop) -> Out<String> {
        if !self.alive() { self.fresh(rules, s)? }
        let t = self.thread.clone(); if let Err(e) = self.call("turn/start", json!({"threadId": t, "effort": "low", "input": [{"type": "text", "text": text}]}), s) { self.p = None; return Err(e); }
        let p = self.p.take().unwrap(); let mut acc = String::new();
        loop {
            let o = p.read(s)?; let a = &o["params"];
            if o["method"] == "account/rateLimits/updated" { let l = &a["rateLimits"]; self.share = ["primary", "secondary"].iter().filter_map(|k| l[*k]["usedPercent"].as_f64()).fold(0.0, f64::max) / 100.0; continue }
            if a["threadId"] != self.thread { continue }
            match o["method"].as_str() {
                Some("item/agentMessage/delta") => { acc += a["delta"].as_str().unwrap_or(""); so_far(&acc) }
                Some("turn/completed") => { if a["turn"]["status"] == "completed" { self.p = Some(p); return Ok(acc); } let e = &a["turn"]["error"]; return Err(Self::trouble(e["message"].as_str().unwrap_or("GPT не ответил"), &e["codexErrorInfo"].to_string())); }
                _ => {}
            }
        }
    }
}

