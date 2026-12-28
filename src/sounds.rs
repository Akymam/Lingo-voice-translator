//! Laughter, crying, sighs, applause: what people do with their voices besides words.
use crate::{ffi::{Str, Stream}, util::*};
use regex::{Captures, Regex};
use std::{ffi::{CStr, CString, c_float, c_int}, sync::{Arc, LazyLock, Mutex}};

#[repr(C)] struct Config { zipformer: Str, ced: Str, threads: c_int, debug: c_int, provider: Str, labels: Str, top: c_int }
#[repr(C)] struct Event { name: Str, index: c_int, prob: c_float }
enum Tagging {}
#[link(name = "sherpa-onnx-c-api", kind = "raw-dylib")]
unsafe extern "C" {
    fn SherpaOnnxCreateAudioTagging(c: *const Config) -> *const Tagging;
    fn SherpaOnnxDestroyAudioTagging(p: *const Tagging);
    fn SherpaOnnxAudioTaggingCreateOfflineStream(p: *const Tagging) -> *const Stream;
    fn SherpaOnnxAudioTaggingCompute(p: *const Tagging, s: *const Stream, top: c_int) -> *const *const Event;
    fn SherpaOnnxAudioTaggingFreeResults(r: *const *const Event);
}

/// Tells what kind of a sound it is.
pub struct Nose { p: *const Tagging, one: Mutex<()> }
unsafe impl Send for Nose {} unsafe impl Sync for Nose {}
impl Nose {
    pub fn new() -> Res<Nose> {
        let d = ROOT.join("models/sounds"); if !d.join("sounds.onnx").exists() { return Err("no model of sounds".into()) }
        let s = |t: String| CString::new(t).unwrap_or_default(); let (m, l, c, none) = (s(d.join("sounds.onnx").to_string_lossy().into()), s(d.join("labels.csv").to_string_lossy().into()), s("cpu".into()), s(String::new()));
        let c = Config { zipformer: none.as_ptr(), ced: m.as_ptr(), threads: 1, debug: 0, provider: c.as_ptr(), labels: l.as_ptr(), top: 8 };
        let p = unsafe { SherpaOnnxCreateAudioTagging(&c) }; if p.is_null() { return Err("the model of sounds has not started".into()) } Ok(Nose { p, one: Mutex::new(()) })
    }
    /// The likeliest kinds with their probabilities.
    pub fn smell(&self, a: &[f32], top: usize) -> Vec<(String, f32)> {
        let _g = lock(&self.one); unsafe {
            let s = SherpaOnnxAudioTaggingCreateOfflineStream(self.p); crate::ffi::SherpaOnnxAcceptWaveformOffline(s, crate::sherpa::RATE as c_int, a.as_ptr(), a.len() as c_int);
            let r = SherpaOnnxAudioTaggingCompute(self.p, s, top as c_int); let mut v = vec![]; let mut i = 0;
            while !r.is_null() && !(*r.add(i)).is_null() { let e = &**r.add(i); v.push((CStr::from_ptr(e.name).to_string_lossy().trim_matches('"').to_string(), e.prob)); i += 1 }
            SherpaOnnxAudioTaggingFreeResults(r); crate::ffi::SherpaOnnxDestroyOfflineStream(s); v
        }
    }
}
impl Drop for Nose { fn drop(&mut self) { unsafe { SherpaOnnxDestroyAudioTagging(self.p) } } }

pub const LAUGH: &str = "😂 смех";
pub const WHISTLE: &str = "😗 свист";
/// What is shown, from what sum of probabilities it is believed, and the names it has in the model.
const KINDS: &[(&str, f32, &[&str])] = &[
    (LAUGH, 0.55, &["Laughter", "Baby laughter", "Giggle", "Snicker", "Belly laugh", "Chuckle, chortle"]),
    ("😢 плач", 0.6, &["Crying, sobbing", "Baby cry, infant cry", "Whimper", "Wail, moan"]), ("👏 аплодисменты", 0.8, &["Clapping", "Applause"]), ("🎉 радостные крики", 0.55, &["Cheering"]), ("😱 крик", 0.65, &["Screaming"]),
    ("😔 вздох", 0.45, &["Sigh"]), ("😯 ахает", 0.55, &["Gasp"]), ("😷 кашель", 0.5, &["Cough", "Throat clearing"]), ("🤧 чихает", 0.5, &["Sneeze"]), ("😴 храп", 0.6, &["Snoring"]), (WHISTLE, 0.65, &["Whistling"]),
];
/// One model for everybody; None if its file is not there: then everything works as before.
pub fn nose() -> Option<Arc<Nose>> { static N: LazyLock<Option<Arc<Nose>>> = LazyLock::new(|| if var("LT_NOSE").is_some_and(|v| v == "0") { None } else { Nose::new().map_err(|e| log(format!("sounds: {e}"))).ok().map(Arc::new) }); N.clone() }

const SING: &[&str] = &["Singing", "Male singing", "Female singing", "Child singing", "Synthetic singing", "Rapping", "Choir", "A capella", "Vocal music", "Song", "Chant", "Yodeling", "Humming"];
const TALK: &[&str] = &["Speech", "Male speech, man speaking", "Female speech, woman speaking", "Child speech, kid speaking", "Conversation", "Narration, monologue", "Shout", "Whispering", "Speech synthesizer"];
/// How much it is a song, any music, and somebody talking.
#[derive(Clone, Copy, Debug)] pub struct Tune { pub sing: f32, pub music: f32, pub talk: f32 }
impl Tune {
    /// A song and not somebody talking with music around. Measured on 144 songs: there `talk` is under 0.1, with talk over music as loud it is over 0.4.
    pub fn song(&self) -> bool { self.talk < 0.2 && self.sing.max(self.music) > 0.1 }
}

pub enum Nature { /** somebody talks, or it is not clear */ Words, /** a sound of a person, or just breath and noise */ Sound(Option<&'static str>) }
fn sum(v: &[(String, f32)], names: &[&str]) -> f32 { v.iter().filter(|x| names.contains(&x.0.as_str())).map(|x| x.1).sum() }
fn kind(v: &[(String, f32)]) -> Option<&'static str> { KINDS.iter().map(|k| (k.0, sum(v, k.2) / k.1)).filter(|k| k.1 >= 1.0).max_by(|a, b| a.1.total_cmp(&b.1)).map(|k| k.0) }
impl Nose {
    fn even(&self, a: &[f32]) -> Option<Vec<(String, f32)>> {
        let top = a.iter().fold(0f32, |m, x| m.max(x.abs())); if top < 0.006 { return None } // silence
        Some(if top < 0.15 { self.smell(&a.iter().map(|x| x * (0.3 / top).min(12.0)).collect::<Vec<_>>(), 10) } else { self.smell(a, 10) })
    }
    pub fn tune(&self, a: &[f32]) -> Option<Tune> {
        let top = a.iter().fold(0f32, |m, x| m.max(x.abs())); if top < 0.006 { return None } let v = if top < 0.15 { self.smell(&a.iter().map(|x| x * (0.3 / top).min(12.0)).collect::<Vec<_>>(), 40) } else { self.smell(a, 40) };
        let best = |n: &[&str]| v.iter().filter(|x| n.contains(&x.0.as_str())).map(|x| x.1).fold(0.0, f32::max); Some(Tune { sing: best(SING), music: best(&["Music"]), talk: best(TALK) })
    }
    /// A sound that is worth telling about.
    /// And whether there is any music; silence: maybe.
    pub fn sound(&self, a: &[f32]) -> (Option<&'static str>, bool) { let Some(v) = self.even(a) else { return (None, true) }; let music = v.iter().any(|x| x.1 > 0.06 && (x.0 == "Music" || SING.contains(&x.0.as_str()))); let Some(k) = kind(&v) else { return (None, music) }; trace(|| format!("sound {k}: {}", v.iter().take(3).map(|x| format!("{} {:.2}", x.0, x.1)).collect::<Vec<_>>().join(", "))); (Some(k), music) }
    /// The recogniser makes up words out of laughter and coughing: were there any?
    /// `haha`: it was heard as "ha ha ha", which is what coughing and clapping look like too. `few`: one or two words, a weak laugh is enough.
    pub fn nature(&self, a: &[f32], haha: bool, few: bool) -> Nature {
        let Some(v) = self.even(a) else { return if haha { Nature::Sound(Some(LAUGH)) } else { Nature::Words } }; if haha { let b = KINDS.iter().map(|k| (k.0, sum(&v, k.2) / k.1)).max_by(|a, b| a.1.total_cmp(&b.1)).filter(|b| b.1 > 0.4); return Nature::Sound(Some(b.map_or(LAUGH, |b| b.0))) } let talk = sum(&v, &["Speech"]).max(sum(&v, &["Male speech, man speaking", "Female speech, woman speaking", "Child speech, kid speaking", "Conversation", "Whispering", "Shout"]));
        trace(|| format!("nature {:.1} s, talk {talk:.2}: {}", a.len() as f64 / 16000.0, v.iter().take(4).map(|x| format!("{} {:.2}", x.0, x.1)).collect::<Vec<_>>().join(", ")));
        match kind(&v) { Some(k) if talk < if k == LAUGH { 0.3 } else { 0.12 } => Nature::Sound(Some(k)), None if few && talk < 0.03 && sum(&v, KINDS[0].2) > 0.3 => Nature::Sound(Some(LAUGH)), None if talk < 0.06 && sum(&v, &["Breathing", "Snort", "Pant", "Sniff", "Wheeze"]) > 0.6 => Nature::Sound(None), _ => Nature::Words }
    }
}

// ---- laughter written in letters ----

static HAHA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(^|[^\p{L}\d'’-])((?:[bm]?w?a?(?:ha){2,}h?|a?(?:hah)+a?|(?:he){2,}h?|(?:hi){2,}|(?:hee){2,}|ha(?:[-,. ]+ha)*h?|heh(?:[-,. ]+heh)*|hee(?:[-,. ]+hee)+|he(?:-he)+|he(?:[-,. ]+he){2,}|ho(?:[-,. ]+ho)+|ah(?:[-, ]+ah){2,}|а?(?:ха){2,}х?|а(?:хах)+а?|аха(?:х|-ха)+|ха(?:[-,. ]+ха)*|хи(?:-?хи)+|хе(?:-?хе)+)(?:[\s,.!?…-]+|$))+").unwrap());
static BITTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(ha[-, ]*ha|ха[-, ]*ха)[,.! ]+((very|so|real|really|how|очень|как) )?(funny|hilarious|смешно)").unwrap()); // that is said, not laughed
/// The phrase without "ha ha ha", and whether there was any. Nothing but laughter: an empty text.
pub fn strip(t: &str) -> (String, bool) {
    if BITTER.is_match(t) || !HAHA.is_match(t) { return (t.into(), false) }
    let r = HAHA.replace_all(t, |c: &Captures| if c[1].is_empty() || c[1].starts_with(char::is_whitespace) { c[1].to_string() } else { format!("{} ", &c[1]) }).trim().to_string();
    let r = r.trim_start_matches([',', '.', '!', '?', '-', '…', ' ']).trim_end_matches([',', '-', ' ']).to_string(); if !r.chars().any(char::is_alphanumeric) { return (String::new(), true) }
    let end = t.trim().chars().last().filter(|c| ".!?…".contains(*c)); let r = match end { Some(c) if !r.ends_with(['.', '!', '?', '…']) => format!("{r}{c}"), _ => r };
    (if t.trim_start().starts_with(char::is_uppercase) { crate::util::first_up(&r) } else { r }, true)
}
/// A face for the screen (the voice does not read it): the person laughed in this phrase, or there is nothing in it but "ouch".
pub fn face(src: &str) -> &'static str {
    if strip(src).1 { return "😂" } let w: Vec<String> = src.split(|c: char| !c.is_alphabetic() && c != '\'').filter(|w| !w.is_empty()).map(str::to_lowercase).collect(); if w.is_empty() || w.len() > 3 || !w.iter().all(|x| x == &w[0] || matches!(x.as_str(), "oh" | "ой" | "ah")) { return "" }
    match w[w.len() - 1].as_str() {
        "wow" | "whoa" | "woah" | "ого" | "вау" => "😮", "ouch" | "ow" | "aïe" | "ай" => "🤕", "oops" | "whoops" | "oups" => "😅", "ew" | "eww" | "yuck" | "beurk" | "фу" => "🤢", "ugh" => "😩", "phew" | "ouf" | "уф" => "😌",
        "aw" | "aww" | "awww" => "🥰", "yay" | "hooray" | "hourra" | "ура" => "🎉", "shh" | "shhh" | "chut" | "тсс" => "🤫", "lol" | "lmao" | "mdr" => "😂", "yikes" => "😬", "brr" | "brrr" => "🥶", _ => "" }
}
/// "смех" goes on for long and is heard every second: it is told once.
#[derive(Default)] pub struct Once(Option<(&'static str, f64)>);
impl Once { pub fn new_one(&mut self, k: &'static str) -> bool { let r = self.0.is_none_or(|l| l.0 != k || now() - l.1 > 7.0); self.0 = Some((k, now())); r } }
