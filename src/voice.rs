//! Speaks translations aloud, a few words at a time, as one unbroken voice made on this computer (see say/).
//! If it cannot start, a simple built-in voice speaks instead, so that there is never silence.
use crate::{say::Maker, sherpa::{Mouth, Tail}, util::*};
use std::{collections::{HashSet, VecDeque}, sync::{Arc, Condvar, LazyLock, OnceLock, Weak, Mutex, atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*}}, time::Duration};

pub const RATE: usize = 48000;
/// Letters the calm voice says in a second.
pub const PACE: f64 = 15.5;

// ---- all pieces as one sound with a changing tempo ----

/// A piece on its way to the headphones: sound is added while the beginning is already playing.
struct Clip { parts: VecDeque<Vec<f32>>, at: usize, done: bool, left: usize, got: usize, expected: f64, joined: bool, n: u64, started: Option<Box<dyn FnOnce() + Send>> }

struct Inner {
    clips: VecDeque<Clip>, now: Option<Clip>, tempo: f64, idle: usize, said: bool, next: u64,
    // Overlap-add: 40 ms pieces, each next one taken where it fits the previous one best.
    buf: Vec<f32>, prev: usize, pos: f64, tail: Vec<f32>, ready: Vec<f32>, ready_at: usize,
}
const HOP: usize = RATE / 50; const WIN: usize = HOP * 2; const SEEK: usize = RATE / 100;

pub struct Stream { i: Mutex<Inner>, wait: AtomicU64, volume: AtomicU32, open: AtomicBool, pub endless: bool, silent: AtomicU64, hann: Vec<f32>, pub wake: (Mutex<bool>, Condvar) }

impl Clip { fn left(&self) -> f64 { (self.left as f64 + if self.done { 0.0 } else { (self.expected * RATE as f64 - self.got as f64).max(0.0) }) / RATE as f64 } }

impl Stream {
    pub fn new(endless: bool) -> Self {
        Stream { i: Mutex::new(Inner { clips: VecDeque::new(), now: None, tempo: 1.0, idle: 0, said: false, next: 1, buf: vec![], prev: 0, pos: 0.0, tail: vec![0.0; HOP], ready: vec![0.0; HOP], ready_at: HOP }),
            wait: AtomicU64::new(0), volume: AtomicU32::new(1f32.to_bits()), open: AtomicBool::new(false), endless, silent: AtomicU64::new(0f64.to_bits()), hann: (0..WIN).map(|i| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / WIN as f64).cos()) as f32).collect(), wake: Default::default() }
    }
    pub fn volume(&self, v: f32) { self.volume.store(v.to_bits(), Relaxed) }
    /// Seconds of text that is not made into sound yet.
    pub fn waiting(&self, s: f64) { self.wait.store(s.to_bits(), Relaxed) }
    /// The person is still talking: more is coming, so it is better to speak a little slower than to fall silent.
    pub fn open(&self, on: bool) { self.open.store(on, Relaxed) }
    pub fn tempo(&self) -> f64 { lock(&self.i).tempo }

    /// Begins a new piece; `joined`: it goes on from the previous one without a pause.
    pub fn begin(&self, expected: f64, joined: bool, started: impl FnOnce() + Send + 'static) -> u64 {
        let mut g = lock(&self.i); let n = g.next; g.next += 1; g.idle = 0;
        g.clips.push_back(Clip { parts: VecDeque::new(), at: 0, done: false, left: 0, got: 0, expected, joined, n, started: Some(Box::new(started)) }); drop(g);
        *lock(&self.wake.0) = true; self.wake.1.notify_all(); n
    }
    fn with(&self, n: u64, f: impl FnOnce(&mut Clip)) { let mut g = lock(&self.i); let g = &mut *g; if let Some(c) = g.now.iter_mut().chain(g.clips.iter_mut()).find(|c| c.n == n) { f(c) } }
    pub fn add(&self, n: u64, p: Vec<f32>) { self.with(n, |c| if !p.is_empty() { c.left += p.len(); c.got += p.len(); c.parts.push_back(p) }) }
    pub fn end(&self, n: u64) { self.with(n, |c| c.done = true) }
    pub fn clear(&self) { let mut g = lock(&self.i); g.clips.clear(); g.now = None; g.buf.clear(); g.prev = 0; g.pos = 0.0; g.tail.fill(0.0); g.ready_at = HOP; g.tempo = 1.0; }
    pub fn empty(&self) -> bool { let g = lock(&self.i); g.clips.is_empty() && g.now.is_none() }
    /// Seconds of sound that have not been heard yet.
    pub fn left(&self) -> f64 { let g = lock(&self.i); (g.now.as_ref().map_or(0.0, Clip::left) + g.clips.iter().map(Clip::left).sum::<f64>()) / g.tempo.max(0.5) }
    /// When the voice fell silent (`util::now`).
    pub fn silent_since(&self) -> f64 { f64::from_bits(self.silent.load(Relaxed)) }

    /// Fills the headphones' buffer. False: silent for long enough, let go of the headphones.
    pub fn read(&self, out: &mut [f32]) -> bool {
        let mut g = lock(&self.i); let g = &mut *g;
        if g.idle > RATE * 3 / 2 && !self.endless { out.fill(0.0); return false; }
        let v = f32::from_bits(self.volume.load(Relaxed));
        for x in out { if g.ready_at == HOP { self.piece(g); g.ready_at = 0; } *x = g.ready[g.ready_at] * v; g.ready_at += 1; }
        true
    }
    pub fn wake_up(&self) { lock(&self.i).idle = 0 }

    fn piece(&self, g: &mut Inner) {
        let all = g.now.as_ref().map_or(0.0, Clip::left) + g.clips.iter().map(Clip::left).sum::<f64>() + f64::from_bits(self.wait.load(Relaxed));
        // Nothing waits: calmly. Behind the talk: quicker, the voice stays clear up to 1.8. Almost out of words while the person goes on: a little slower.
        let aim = if self.endless && all > 1.0 { (1.0 + (all - 1.0) * 0.16).min(1.5) } else if all > 1.8 { (1.0 + (all - 1.8) * 0.13).min(1.6) } else if all < 0.8 && self.open.load(Relaxed) && g.now.is_some() { 0.92 } else { 1.0 };
        g.tempo += (aim - g.tempo) * if aim > g.tempo { 0.05 } else { 0.03 }; if (g.tempo - 1.0).abs() < 0.01 && aim == 1.0 { g.tempo = 1.0 }
        self.fill(g, g.pos as usize + SEEK + WIN + HOP);
        let mut at = g.pos as usize; let natural = g.prev + HOP;
        if g.tempo == 1.0 { at = natural } else { // the place near "at" that continues the previous piece most smoothly
            let mut near = at; let mut best = f64::MIN;
            for d in (at.saturating_sub(SEEK)..=at + SEEK).step_by(6) { let s = fit(&g.buf, natural, d, 6); if s > best { best = s; near = d } }
            best = f64::MIN; for d in near.saturating_sub(6)..=near + 6 { let s = fit(&g.buf, natural, d, 2); if s > best { best = s; at = d } }
        }
        for i in 0..HOP { g.ready[i] = g.tail[i] + g.buf[at + i] * self.hann[i]; g.tail[i] = g.buf[at + HOP + i] * self.hann[HOP + i]; }
        g.prev = at; g.pos = if g.tempo == 1.0 { at as f64 } else { g.pos } + HOP as f64 * g.tempo;
        let cut = g.prev.min((g.pos as usize).saturating_sub(SEEK)); // what is behind is not needed any more
        if cut > RATE / 4 { g.buf.drain(..cut); g.prev -= cut; g.pos -= cut as f64; }
    }

    fn fill(&self, g: &mut Inner, need: usize) {
        while g.buf.len() < need {
            if g.now.is_none() && let Some(mut c) = g.clips.pop_front() {
                if let Some(f) = c.started.take() { f() }
                if g.said { let q = if c.joined { 0.0 } else if g.tempo > 1.08 || !g.clips.is_empty() { 0.06 } else { 0.18 }; g.buf.resize(g.buf.len() + (q * RATE as f64) as usize, 0.0); }
                g.said = true; g.now = Some(c); continue;
            }
            if let Some(c) = &mut g.now {
                if let Some(p) = c.parts.front() {
                    let k = (need - g.buf.len()).min(p.len() - c.at); g.buf.extend_from_slice(&p[c.at..c.at + k]); c.at += k; c.left -= k; if c.at == p.len() { c.parts.pop_front(); c.at = 0; }
                    g.idle = 0; self.silent.store(now().to_bits(), Relaxed); continue;
                }
                if c.done { g.now = None; continue }
            }
            let k = need - g.buf.len(); if g.now.is_none() { g.idle = (g.idle + k).min(RATE * 60); if g.idle > RATE / 3 { g.said = false } }
            g.buf.resize(need, 0.0); // nothing to say, or the next part is still being made
        }
    }
}
fn fit(b: &[f32], x: usize, y: usize, step: usize) -> f64 {
    let (mut s, mut e) = (0f32, 1e-6f32); let (p, q) = (&b[x..x + HOP], &b[y..y + HOP]);
    let mut i = 0; while i < HOP { s += p[i] * q[i]; e += q[i] * q[i]; i += step; } (s / e.sqrt()) as f64
}

// ---- words in, voice out ----

/// `Mine`: what the others hear instead of me, in English or French.
pub enum Kind { Russian, Mine(Tongues) }
/// The clean voices for my speech. Only the one that is used stays in memory.
pub struct Tongues { all: Mutex<[Option<Arc<Mouth>>; 2]>, tail: Option<Arc<Tail>>, fr: AtomicBool, tidy: AtomicBool }
impl Tongues {
    pub fn new(fr: bool) -> Res<Tongues> { let tail = if Tail::there() { Some(Arc::new(Tail::new()?)) } else { None }; let t = Tongues { all: Default::default(), tail, fr: AtomicBool::new(fr), tidy: AtomicBool::new(false) }; t.mouth(fr)?.say("Okay.", 16, 1.0); Ok(t) }
    /// Loads it, if it is not there: takes a second.
    pub fn mouth(&self, fr: bool) -> Res<Arc<Mouth>> { if let Some(m) = &lock(&self.all)[fr as usize] { return Ok(m.clone()) } let m = Arc::new(Mouth::mine(fr, self.tail.clone())?); Ok(lock(&self.all)[fr as usize].get_or_insert(m).clone()) }
}
/// A few words of my translation on their way to become sound. Some are made ahead, before it is decided to say them.
struct Part { text: String, fr: bool, go: bool, wanted: AtomicBool, begun: AtomicBool, /** Has left the slowest step. */ passed: AtomicBool, sound: OnceLock<Vec<f32>> }
#[derive(Default)] struct Bench { parts: Mutex<VecDeque<Arc<Part>>>, bell: Condvar, stop: AtomicBool }
struct Piece { id: i64, text: String, end: bool, heard: f64, fr: bool }
#[derive(Default)] struct Todo { q: VecDeque<Piece>, making: f64, epoch: u64, stop: bool }

pub struct Voice { me: Weak<Voice>, pub out: Arc<Stream>, maker: Arc<Maker>, todo: Mutex<Todo>, new: Condvar, kind: Kind, plain: Mutex<Option<Mouth>>, on: AtomicBool, loaded: AtomicBool, bad: AtomicU32, aloud: Mutex<VecDeque<(f64, String)>>, bench: Bench, pub told: Box<dyn Fn(Told) + Send + Sync> }
/// What happens to the words given to the voice.
pub enum Told { /** starts to sound: phrase, words, seconds since they were said by the person */ Start(i64, String, f64), /** the whole phrase has been heard */ End(i64), Skipped(i64), Trouble(String), /** the natural voice is in memory */ Loaded }

const LEAD: f64 = 0.55; const FAR: f64 = 14.0; const CALM: f64 = 1.12;

impl Voice {
    pub fn new(maker: Arc<Maker>, kind: Kind, told: impl Fn(Told) + Send + Sync + 'static) -> Arc<Voice> {
        let endless = matches!(kind, Kind::Mine(_));
        let v = Arc::new_cyclic(|me| Voice { me: me.clone(), out: Arc::new(Stream::new(endless)), maker, todo: Default::default(), new: Condvar::new(), kind, plain: Mutex::new(None), on: AtomicBool::new(endless), loaded: AtomicBool::new(false), bad: AtomicU32::new(0), aloud: Default::default(), bench: Default::default(), told: Box::new(told) });
        if endless { for _ in 0..MAKERS { let w = v.clone(); std::thread::Builder::new().name("parts".into()).spawn(move || w.make_parts()).unwrap(); } }
        let w = v.clone(); std::thread::Builder::new().name("voice".into()).spawn(move || w.work()).unwrap(); v
    }
    /// The natural voice is in memory.
    pub fn loaded(&self) -> bool { self.loaded.load(SeqCst) }
    pub fn on(&self) -> bool { self.on.load(Relaxed) }
    /// Turning on also loads the voice, so that the first phrase does not wait.
    pub fn turn(&self, on: bool) { if self.on.swap(on, SeqCst) == on { return } if on { self.push(0, "", true, 0.0) } else { self.silence() } }
    pub fn stop(&self) { let mut g = lock(&self.todo); g.stop = true; g.epoch += 1; g.q.clear(); self.new.notify_all(); drop(g); self.bench.stop.store(true, SeqCst); { let _g = lock(&self.bench.parts); self.bench.bell.notify_all(); } self.out.clear() }

    /// The next words of a phrase. `end`: the phrase is over.
    pub fn push(&self, id: i64, text: &str, end: bool, heard: f64) {
        if !self.on() && id >= 0 { return }
        let mut g = lock(&self.todo); g.q.push_back(Piece { id, text: text.into(), end, heard, fr: self.french() }); self.count(&g); drop(g); self.new.notify_all();
    }
    pub fn silence(&self) { let mut g = lock(&self.todo); g.epoch += 1; g.q.clear(); g.making = 0.0; self.count(&g); drop(g); self.out.clear() }
    fn count(&self, g: &Todo) -> f64 { let s = g.making + g.q.iter().map(|p| chars(&p.text)).sum::<usize>() as f64 / PACE; self.out.waiting(s); s }
    /// How far the voice is behind: seconds of everything that is still to be heard.
    pub fn behind(&self) -> f64 { if !self.on() { return 0.0 } let g = lock(&self.todo); self.count(&g) + self.out.left() }
    /// Seconds without a voice; below zero: there is still so much to listen to.
    /// How often to listen again to what I am saying, ms: more often while the listener waits for the next words.
    pub fn often(&self) -> u32 { if self.hungry() > -0.7 { 240 } else { 400 } }
    pub fn hungry(&self) -> f64 { let b = self.behind(); if b > 0.0 { -b } else { now() - self.out.silent_since() } }

    fn work(&self) {
        let mut before = 0; // the phrase that was being said
        loop {
            let mut g = lock(&self.todo);
            loop {
                if g.stop { return }
                if let Some(p) = g.q.front() && self.out.left() < match &self.kind { Kind::Mine(_) if p.end => 1.4, Kind::Mine(_) => 0.7, _ => LEAD } { break } // a whole phrase cannot change any more: it is made while the previous one is still heard
                let ms = if g.q.is_empty() { 500 } else { 15 }; g = self.new.wait_timeout(g, Duration::from_millis(ms)).map(|x| x.0).unwrap_or_else(|e| e.into_inner().0);
            }
            // everything that has come for this phrase meanwhile goes together
            let mut p = g.q.pop_front().unwrap(); let id = p.id;
            while !p.end && g.q.front().is_some_and(|n| n.id == id && chars(&p.text) + chars(&n.text) < 170) { let n = g.q.pop_front().unwrap(); p.text += &n.text; p.end = n.end; p.heard = n.heard; }
            let late = g.q.iter().map(|p| chars(&p.text)).sum::<usize>() as f64 / PACE;
            if id > 0 && late > FAR { while g.q.front().is_some_and(|n| n.id == id) { g.q.pop_front(); } self.count(&g); drop(g); (self.told)(Told::Skipped(id)); continue } // it stays on the screen
            let epoch = g.epoch; let text = p.text.trim().trim_start_matches([',', '.', ';', ':', '!', '?', '…', '—', ' ']).to_string(); let long = chars(&text) as f64 / PACE; g.making = long; self.count(&g); drop(g);
            let load = id == 0 && text.is_empty();
            if !load && !text.chars().any(char::is_alphanumeric) { lock(&self.todo).making = 0.0; if p.end { self.finish(id) } before = 0; continue }
            let joined = id == before;
            if let Kind::Mine(k) = &self.kind { // short parts, the first one sounds while the others are being made
                if !load { let t0 = now(); self.say_mine(k, id, &text, p.end, p.fr, p.heard, joined, epoch); trace(|| format!("made in {:.0} ms: {text}", (now() - t0) * 1000.0)); } { let mut g = lock(&self.todo); g.making = 0.0; self.count(&g); }
                if load { self.loaded.store(true, SeqCst); (self.told)(Told::Loaded) } if p.end { self.finish(id); before = 0 } else { before = id } continue
            }
            let mut clip = 0;
            let go = !p.end; let said = text.clone(); let heard = p.heard;
            let t0 = now(); let r = self.make(&text, go, &mut |pcm, rate| {
                if lock(&self.todo).epoch != epoch { return }
                let pcm = if rate == RATE { pcm } else { crate::wav::rate(&pcm, rate, RATE) };
                if clip == 0 {
                    let me = self.me.clone(); let t = said.clone();
                    clip = self.out.begin(long, joined, move || if let Some(v) = me.upgrade() { v.aloud(id, &t, heard) }); lock(&self.todo).making = 0.0; let g = lock(&self.todo); self.count(&g);
                }
                self.out.add(clip, pcm);
            });
            if clip > 0 { self.out.end(clip) }
            { let mut g = lock(&self.todo); g.making = 0.0; self.count(&g); }
            trace(|| format!("made in {:.0} ms: {text}", (now() - t0) * 1000.0));
            if load { crate::child::trim_self(); self.loaded.store(true, SeqCst); (self.told)(Told::Loaded) }
            if let Err(e) = r { log(format!("voice: {e}")) }
            if p.end { self.finish(id); before = 0 } else { before = id }
        }
    }
    fn finish(&self, id: i64) { if id <= 0 { return } let me = self.me.clone(); let n = self.out.begin(0.0, true, move || if let Some(v) = me.upgrade() { (v.told)(Told::End(id)) }); self.out.end(n); }

    fn aloud(&self, id: i64, t: &str, heard: f64) {
        let mut a = lock(&self.aloud); a.push_back((now(), t.into())); if a.len() > 40 { a.pop_front(); } drop(a);
        (self.told)(Told::Start(id, t.into(), now() - heard));
    }
    /// Are these words, heard between the two moments, what the voice was saying then? The user's microphone may hear it.
    pub fn saying(&self, heard: &str, from: f64, to: f64) -> bool {
        let said = lock(&self.aloud).iter().filter(|x| x.0 < to && x.0 + chars(&x.1) as f64 / PACE * 1.25 + 1.0 > from).map(|x| x.1.as_str()).collect::<Vec<_>>().join(" "); same_words(heard, &said)
    }

    fn make(&self, t: &str, go: bool, got: &mut dyn FnMut(Vec<f32>, usize)) -> Res<()> {
        match &self.kind {
            Kind::Mine(_) => Ok(()),
            Kind::Russian => {
                if self.bad.load(Relaxed) < 3 || !Mouth::spare() {
                    let mut any = false; match self.maker.text(t, go, &mut |p| { any = true; got(p, RATE) }) {
                        Ok(()) => { self.bad.store(0, Relaxed); return Ok(()) }
                        Err(e) if crate::say::genuine().is_err() => { if self.bad.swap(1, Relaxed) == 0 { (self.told)(Told::Trouble(e.to_string())) } return Ok(()) }
                        Err(e) => { log(format!("natural voice: {e}")); if self.bad.fetch_add(1, Relaxed) == 2 { (self.told)(Told::Trouble(if Mouth::spare() { "Основной голос не запустился, озвучиваю запасным. Подробности в log.txt" } else { "Голос не запустился, перевод остаётся текстом. Подробности в log.txt" }.into())) } if any || !Mouth::spare() { return Ok(()) } }
                    }
                }
                if t.is_empty() { return Ok(()) }
                let mut g = lock(&self.plain); if g.is_none() { *g = Some(Mouth::plain_russian()?) } let m = g.as_ref().unwrap(); got(m.say(t, 0, CALM as f32), m.rate); Ok(())
            }
        }
    }
}

// ---- my translation, in short parts ----

/// So many parts are made at the same time.
const MAKERS: usize = 2;

impl Voice {
    pub fn french(&self) -> bool { matches!(&self.kind, Kind::Mine(k) if k.fr.load(SeqCst)) }
    /// Loads the voice for the other language, so that the change is not heard.
    pub fn prepare(&self, fr: bool) -> Res<()> { if let Kind::Mine(k) = &self.kind { k.mouth(fr)?; } Ok(()) }
    /// Everything pushed from now on is in this language.
    pub fn speak_french(&self, fr: bool) { if let Kind::Mine(k) = &self.kind && k.fr.swap(fr, SeqCst) != fr { k.tidy.store(true, SeqCst) } }

    fn say_mine(&self, k: &Tongues, id: i64, text: &str, end: bool, fr: bool, heard: f64, joined: bool, epoch: u64) {
        let parts = self.parts(text, end, fr); let mut rest: f64 = parts.iter().map(|p| chars(&p.text) as f64 / PACE).sum();
        for (i, p) in parts.iter().enumerate() {
            let mut g = lock(&self.bench.parts); while p.sound.get().is_none() { if self.bench.stop.load(SeqCst) { return } g = self.bench.bell.wait_timeout(g, Duration::from_millis(200)).map(|x| x.0).unwrap_or_else(|e| e.into_inner().0) } g.retain(|x| !Arc::ptr_eq(x, p)); drop(g);
            if lock(&self.todo).epoch != epoch { continue } let a = p.sound.get().unwrap(); rest -= chars(&p.text) as f64 / PACE;
            if !a.is_empty() { let me = self.me.clone(); let t = p.text.clone(); let c = self.out.begin(a.len() as f64 / RATE as f64, joined || i > 0, move || if let Some(v) = me.upgrade() { v.aloud(id, &t, heard) }); self.out.add(c, a.clone()); self.out.end(c); }
            let mut g = lock(&self.todo); g.making = rest.max(0.0); self.count(&g);
        }
        if fr == k.fr.load(SeqCst) && k.tidy.swap(false, SeqCst) { lock(&k.all)[!fr as usize] = None; crate::child::trim_self() } // the other language is not needed any more
    }

    /// Cuts the words where the sense lets it. The first part is short if the listener is waiting; one that has been made ahead comes first.
    fn parts(&self, text: &str, end: bool, fr: bool) -> Vec<Arc<Part>> {
        let w: Vec<&str> = text.split_whitespace().collect(); let mut r: Vec<Arc<Part>> = vec![]; let mut at = 0; let mut hurry = self.out.left() < 0.6; let mut g = lock(&self.bench.parts);
        if let Some((p, n)) = g.iter().rev().filter(|p| !p.wanted.load(SeqCst) && p.fr == fr).find_map(|p| { let n = p.text.split_whitespace().count(); (n <= w.len() && (n < w.len() || !end) && fits(&w[..n], &p.text) && !(w.len() - n == 1 && chars(w[n]) < 6)).then(|| (p.clone(), n)) }) { trace(|| format!("made ahead: {}", p.text)); p.wanted.store(true, SeqCst); r.push(p); at = n; hurry = false }
        g.retain(|p| p.wanted.load(SeqCst) || p.begun.load(SeqCst) && p.sound.get().is_none()); // what was not guessed right
        while at < w.len() { let n = bite(&w[at..], hurry, fr); let last = at + n == w.len(); let p = Arc::new(Part { text: w[at..at + n].join(" "), fr, go: !(last && end), wanted: AtomicBool::new(true), begun: AtomicBool::new(false), passed: AtomicBool::new(false), sound: OnceLock::new() }); g.push_back(p.clone()); r.push(p); at += n; hurry = false }
        self.bench.bell.notify_all(); r
    }
    /// These words will probably be said next: the first few can already be made. If something else is said, nobody hears them.
    pub fn ahead(&self, text: &str) {
        if self.bench.stop.load(SeqCst) || self.out.left() > 2.0 || !lock(&self.todo).q.is_empty() { return } let w: Vec<&str> = text.split_whitespace().collect(); if w.len() < 2 { return }
        let fr = self.french(); let n = bite(&w, self.out.left() < 0.9, fr); let text = w[..n].join(" "); let mut g = lock(&self.bench.parts); if g.iter().any(|p| p.fr == fr && p.text == text) { return }
        g.retain(|p| p.wanted.load(SeqCst) || p.begun.load(SeqCst)); while g.len() > 6 { let Some(i) = g.iter().position(|p| !p.wanted.load(SeqCst)) else { break }; g.remove(i); }
        g.push_back(Arc::new(Part { text, fr, go: true, wanted: AtomicBool::new(false), begun: AtomicBool::new(false), passed: AtomicBool::new(false), sound: OnceLock::new() })); self.bench.bell.notify_all();
    }
    fn make_parts(&self) {
        let Kind::Mine(k) = &self.kind else { return };
        loop {
            let p = { let mut g = lock(&self.bench.parts); loop {
                if self.bench.stop.load(SeqCst) { return } let on = |b: &AtomicBool| b.load(SeqCst);
                // The video card does one thing at a time, so what is said first is also made first; what is only guessed waits until there is nothing else to do.
                let busy = |sure: bool| g.iter().any(|p| on(&p.begun) && !on(&p.passed) && (!sure || on(&p.wanted)));
                let p = g.iter().find(|p| !on(&p.begun) && on(&p.wanted)).filter(|_| !busy(true)).or_else(|| if busy(false) || g.iter().any(|p| p.sound.get().is_none() && (on(&p.begun) != on(&p.wanted))) { None } else { g.iter().rev().find(|p| !on(&p.begun)) });
                if let Some(p) = p { p.begun.store(true, SeqCst); break p.clone() } g = self.bench.bell.wait(g).unwrap_or_else(|e| e.into_inner());
            } };
            let t = if p.go && !p.text.ends_with(['.', '!', '?', ',', ';', ':', '…']) { format!("{},", p.text) } else { p.text.clone() }; let t0 = now(); let mut a = vec![];
            match k.mouth(p.fr) { Ok(m) => { let (who, pace, tone, loud) = Mouth::MINE[p.fr as usize]; let w = m.say(&t, who, pace); let t1 = now(); p.passed.store(true, SeqCst); { let _g = lock(&self.bench.parts); self.bench.bell.notify_all(); } self.maker.own(&w, m.rate, p.go, Some((tone, loud)), &mut |x| a = x); trace(|| format!("{}words {:.0} ms, timbre {:.0} ms, sound {:.1} s: {t}", if p.wanted.load(SeqCst) { "" } else { "ahead: " }, (t1 - t0) * 1000.0, (now() - t1) * 1000.0, a.len() as f64 / RATE as f64)) } Err(e) => log(format!("voice: {e}")) }
            let _ = p.sound.set(a); let _g = lock(&self.bench.parts); self.bench.bell.notify_all();
        }
    }
}
/// The same words; only a comma may be missing at the end.
fn fits(w: &[&str], made: &str) -> bool { let t = w.join(" "); t == made || t.trim_end_matches(',') == made.trim_end_matches(',') }

static STAYS: LazyLock<HashSet<&str>> = LazyLock::new(|| "do,does,did,am,been,being,no,all,some,any,every,each,more,most,what,how,where,why,as,than,about,like,gonna,wanna,gotta,need,want,let,let's,i'll,i've,i'd,we'll,we've,you're,you'll,you've,that's,there's,what's,here's,can't,won't,didn't,doesn't,isn't,wasn't,aren't,couldn't,wouldn't,shouldn't,haven't,hasn't,one,two,three,four,five,six,seven,eight,nine,ten,mr.,mrs.,dr.,vs.,then,puis,alors,après,d'abord,first,also,only,too,much,many,new,old,good,big".split(',').collect()); // the next word belongs to these
static CLINGS: LazyLock<HashSet<&str>> = LazyLock::new(|| "the,a,an,my,your,our,his,her,their,its,this,these,le,la,les,l'un,un,une,mon,ma,mes,ton,ta,tes,son,sa,ses,ce,cette,ces,is,are,was,were,will,would,can,could,has,have,est,sont,était,yesterday,today,tomorrow,now,here,there,hier,demain,maintenant,ici,trop,très,ça,quoi,à,it,him,them,me,us,up,down,off,out,back,over,away,too,either,yet,of,not,else,ago,enough,pas,plus,jamais,rien,personne,de,du,des,d'un,d'une,moi,toi,lui,là,aussi,encore,déjà,non".split(',').collect()); // and these to the one before
static OPENS: LazyLock<HashSet<&str>> = LazyLock::new(|| "and,but,or,so,because,that,which,who,if,when,while,where,then,to,for,with,without,from,in,on,at,by,into,after,before,until,since,than,i,we,they,he,she,it's,i'm,we're,they're,et,mais,ou,donc,parce,que,qui,quand,si,où,puis,alors,pour,avec,sans,dans,sur,sous,par,chez,après,avant,depuis,pendant,comme,je,tu,on,nous,vous,ils,elles,c'est,j'ai".split(',').collect());
/// How many words make the next part.
pub fn bite(w: &[&str], hurry: bool, fr: bool) -> usize {
    let (least, good, most) = if hurry { (2, 3, 6) } else { (4, 8, 12) }; let n = w.len(); let low = |s: &str| s.trim_matches(['.', '!', '?', ',', ';', ':', '…', '"']).to_lowercase().replace('’', "'"); let mut best = 0;
    for k in 1..n {
        let (p, next) = (low(w[k - 1]), low(w[k])); let mark = w[k - 1].chars().last().unwrap_or(' '); if ".!?…".contains(mark) && !STAYS.contains(w[k - 1].to_lowercase().as_str()) && (k > 1 || !hurry && chars(&p) > 3) { return k }
        if k < least { continue } if ",;:".contains(mark) { return k } if crate::chain::leans(&p, fr) || STAYS.contains(p.as_str()) || CLINGS.contains(next.as_str()) || n - k < 2 { continue }
        if k >= good || OPENS.contains(next.as_str()) || next.starts_with("qu'") || next.starts_with("j'") { return k } best = k; if k >= most { return k }
    }
    if n > most + 3 && best > 0 { best } else { n }
}

/// At least three words, most of them in the same order. Shorter ones ("да, понял") people say themselves.
pub fn same_words(heard: &str, said: &str) -> bool {
    let list = |s: &str| s.split(|c: char| !c.is_alphanumeric()).map(key).filter(|w| !w.is_empty()).map(|w| w.chars().collect::<Vec<_>>()).collect::<Vec<_>>();
    let same = |x: &[char], y: &[char]| x == y || x.len() > 4 && y.len() > 4 && x[..x.len() - 2] == y[..y.len().min(x.len() - 2)]; // an ending is easily misheard
    let (a, b) = (list(heard), list(said)); if a.len() < 3 || b.len() < 3 { return false; }
    let mut d = vec![0; b.len() + 1]; // the longest common row of words
    for w in &a { let mut p = 0; for j in 1..=b.len() { let t = d[j]; d[j] = if same(w, &b[j - 1]) { p + 1 } else { t.max(d[j - 1]) }; p = t; } }
    d[b.len()] >= 3 && d[b.len()] as f64 >= a.len() as f64 * 0.65
}
