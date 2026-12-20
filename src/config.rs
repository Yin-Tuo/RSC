//! Settings file: key=value TOML subset, dependency-free.
use std::path::Path;

pub const APP: &str = "rsc";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Vk { F(u8), C(u8), PrintScreen }

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Combo { pub ctrl: bool, pub shift: bool, pub alt: bool, pub win: bool, pub key: Vk }

impl Combo {
    pub const fn plain(k: Vk) -> Self { Combo { ctrl: false, shift: false, alt: false, win: false, key: k } }
}

impl std::fmt::Display for Vk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self { Vk::F(n) => write!(f, "F{n}"), Vk::C(c) => write!(f, "{}", *c as char), Vk::PrintScreen => write!(f, "PrintScreen") }
    }
}

impl Vk {
    /// Build a Vk from a raw Windows VK code (WM_KEYDOWN wparam).
    pub fn from_code(vk: u16) -> Vk {
        if (0x70..=0x87).contains(&vk) { // VK_F1..VK_F12 are 0x70..0x7B; F13.. on some layouts
            return Vk::F((vk - 0x70 + 1) as u8);
        }
        if vk == 0x2C /* PrintScreen */ {
            return Vk::PrintScreen;
        }
        // Letters/digits: VK codes match ASCII for A-Z (0x41..0x5A) and 0-9 (0x30..0x39).
        Vk::C(vk as u8)
    }
}
impl std::fmt::Display for Combo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.ctrl { write!(f, "Ctrl+")?; } if self.shift { write!(f, "Shift+")?; }
        if self.alt { write!(f, "Alt+")?; } if self.win { write!(f, "Win+")?; }
        write!(f, "{}", self.key)
    }
}

pub fn parse_vk(s: &str) -> Option<Vk> {
    let s = s.trim(); let lo = s.to_ascii_lowercase();
    if matches!(lo.as_str(), "printscreen"|"prtsc"|"prtscn") { return Some(Vk::PrintScreen); }
    if let Some(n) = lo.strip_prefix('f') { if let Ok(n) = n.parse::<u8>() { if (1..=24).contains(&n) { return Some(Vk::F(n)); } } }
    let b = s.as_bytes(); if b.len() == 1 && b[0].is_ascii_alphanumeric() { return Some(Vk::C(b[0].to_ascii_uppercase())); }
    None
}
pub fn parse_combo(s: &str) -> Option<Combo> {
    let mut c = Combo::plain(Vk::F(9)); let mut k = None;
    for p in s.split('+').map(str::trim).filter(|p| !p.is_empty()) {
        match p.to_ascii_lowercase().as_str() {
            "ctrl"|"control" => c.ctrl = true, "shift" => c.shift = true,
            "alt" => c.alt = true, "win"|"super"|"meta" => c.win = true,
            _ => { if k.is_some() { return None; } k = Some(parse_vk(p)?); }
        }
    }
    c.key = k?; Some(c)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Src { Off, Loop, Mic, Both }
impl Src {
    pub fn tag(&self) -> &'static str { match self { Src::Off=>"off", Src::Loop=>"system", Src::Mic=>"mic", Src::Both=>"both" } }
    pub fn from_tag(s: &str) -> Option<Src> { match s { "off"=>Some(Src::Off), "system"=>Some(Src::Loop), "mic"|"microphone"=>Some(Src::Mic), "both"=>Some(Src::Both), _=>None } }
    pub fn next(&self) -> Src { match self { Src::Off=>Src::Loop, Src::Loop=>Src::Mic, Src::Mic=>Src::Both, Src::Both=>Src::Off } }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Loc { Auto, En, Zh }
impl Loc { pub fn tag(&self)->&'static str { match self { Loc::Auto=>"auto", Loc::En=>"en", Loc::Zh=>"zh" } }
    pub fn from_tag(s:&str)->Option<Loc> { match s { "auto"=>Some(Loc::Auto), "en"=>Some(Loc::En), "zh"|"zh-cn"|"zh-hans"=>Some(Loc::Zh), _=>None } } }

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bg { None, Graphite, Ocean, Sunset, Snow, Forest, Rose, Lavender, Sky }
impl Bg {
    pub fn tag(&self)->&'static str { match self { Bg::None=>"none", Bg::Graphite=>"graphite", Bg::Ocean=>"ocean", Bg::Sunset=>"sunset", Bg::Snow=>"snow", Bg::Forest=>"forest", Bg::Rose=>"rose", Bg::Lavender=>"lavender", Bg::Sky=>"sky" } }
    pub fn from_tag(s:&str)->Option<Bg> { match s { "none"|"off"=>Some(Bg::None), "graphite"=>Some(Bg::Graphite), "ocean"=>Some(Bg::Ocean), "sunset"=>Some(Bg::Sunset), "snow"=>Some(Bg::Snow), "forest"=>Some(Bg::Forest), "rose"=>Some(Bg::Rose), "lavender"=>Some(Bg::Lavender), "sky"=>Some(Bg::Sky), _=>None } }
    pub fn colors(&self)->(u32,u32) { match self { Bg::None=>(0xFF000000,0xFF000000), Bg::Graphite=>(0xFF2A2E37,0xFF15171C), Bg::Ocean=>(0xFF203A5C,0xFF0B1A2E), Bg::Sunset=>(0xFFE79A6B,0xFF6E3A6B), Bg::Snow=>(0xFFF5F7FB,0xFFDAE0EA), Bg::Forest=>(0xFF2F5D40,0xFF102A1C), Bg::Rose=>(0xFFD87A93,0xFF6B2740), Bg::Lavender=>(0xFF8E7CC9,0xFF3F3273), Bg::Sky=>(0xFFBFD9F2,0xFF8FB8E0) } }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Edge { Off, Top, Bottom, Left, Right }
impl Edge { pub fn tag(&self)->&'static str { match self { Edge::Off=>"none", Edge::Top=>"top", Edge::Bottom=>"bottom", Edge::Left=>"left", Edge::Right=>"right" } }
    pub fn from_tag(s:&str)->Option<Edge> { match s { "none"|"off"=>Some(Edge::Off), "top"=>Some(Edge::Top), "bottom"=>Some(Edge::Bottom), "left"=>Some(Edge::Left), "right"=>Some(Edge::Right), _=>None } } }

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub fps: u32, pub bitrate: u32, pub sound: Src, pub cursor: bool,
    pub glow: bool, pub keys: bool, pub export_bg: Bg, pub shot_bg: Bg,
    pub watermark: String, pub edge: Edge, pub strip: String, pub strip_h: i32,
    /// Caption strip switch (menu checkbox). Default on; with no text the
    /// strip draws nothing at all, so "on + empty" leaves the video untouched.
    pub strip_on: bool,
    pub zoom: bool, pub lang: Loc,
    pub rec: Combo, pub pause: Combo, pub stop: Combo, pub shot: Combo, pub snip: Combo,
    pub frame: Option<(i32,i32,i32,i32)>, pub cam_round: bool, pub cam: Option<(i32,i32,i32,i32)>,
    /// Where the user last dragged the toolbar (screen px); None = auto-dock.
    pub bar: Option<(i32,i32)>,
}
impl Default for Settings {
    fn default() -> Self { Settings {
        fps: 30, bitrate: 0, sound: Src::Loop, cursor: true, glow: false, keys: true,
        export_bg: Bg::None, shot_bg: Bg::Ocean, watermark: String::new(),
        edge: Edge::Top, strip: String::new(), strip_h: 0, strip_on: true, zoom: false, lang: Loc::Auto,
        rec: Combo::plain(Vk::F(9)), pause: Combo::plain(Vk::F(7)), stop: Combo::plain(Vk::F(10)), shot: Combo::plain(Vk::F(8)),
        snip: Combo { ctrl: false, shift: false, alt: true, win: false, key: Vk::C(b'A') },
        frame: None, cam_round: true, cam: None, bar: None,
    }}
}

fn strip_comment(l: &str) -> &str { let mut in_s = false; for (i,c) in l.char_indices() { match c { '"'=>in_s=!in_s, '#' if !in_s=>return &l[..i], _=>{} } } l }
fn pb(v: &str)->Option<bool> { match v { "true"=>Some(true), "false"=>Some(false), _=>None } }
fn uq(v: &str)->&str { v.strip_prefix('"').and_then(|v|v.strip_suffix('"')).unwrap_or(v) }

impl Settings {
    /// Is the caption strip switched on? (A missing edge or an edge set to
    /// "none" counts as off as well.)
    pub fn strip_enabled(&self) -> bool {
        self.strip_on && self.edge != Edge::Off
    }
    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        let (mut fx,mut fy,mut fw,mut fh)=(None,None,None,None); let (mut cx,mut cy,mut cw,mut ch)=(None,None,None,None);
        let (mut bx,mut by)=(None,None);
        for raw in text.lines() { let l = strip_comment(raw).trim(); if l.is_empty() { continue; }
            let Some((k,v)) = l.split_once('=') else { continue }; let (k,v)=(k.trim(),v.trim());
            match k {
                "fps"=>{if let Ok(n)=v.parse(){s.fps=n;}}
                "bitrate"=>{if let Ok(n)=v.parse(){s.bitrate=n;}}
                "sound_source"=>{if let Some(x)=Src::from_tag(uq(v)){s.sound=x;}}
                "sound"=>{if let Some(b)=pb(v){s.sound=if b{Src::Loop}else{Src::Off};}}
                "cursor"=>{if let Some(b)=pb(v){s.cursor=b;}}
                "glow"|"highlight"=>{if let Some(b)=pb(v){s.glow=b;}}
                "keys"|"key_badges"=>{if let Some(b)=pb(v){s.keys=b;}}
                "backdrop"|"export_backdrop"=>{if let Some(x)=Bg::from_tag(uq(v)){s.export_bg=x;}}
                "shot_bg"|"snapshot_backdrop"=>{if let Some(x)=Bg::from_tag(uq(v)){s.shot_bg=x;}}
                "watermark"=>s.watermark=uq(v).to_string(),
                "edge"|"caption_edge"=>{if let Some(x)=Edge::from_tag(uq(v)){s.edge=x;}}
                "strip"|"caption_text"=>s.strip=uq(v).replace("\\n","\n"),
                "strip_h"|"caption_size"=>{if let Ok(n)=v.parse(){s.strip_h=n;}}
                "strip_on"|"caption_on"|"caption_enabled"=>{if let Some(b)=pb(v){s.strip_on=b;}}
                "zoom"|"autozoom"|"zoom_to_clicks"=>{if let Some(b)=pb(v){s.zoom=b;}}
                "lang"|"language"=>{if let Some(x)=Loc::from_tag(uq(v)){s.lang=x;}}
                "combo_rec"|"hotkey_record"=>{if let Some(c)=parse_combo(uq(v)){s.rec=c;}}
                "combo_pause"|"hotkey_pause"=>{if let Some(c)=parse_combo(uq(v)){s.pause=c;}}
                "combo_stop"|"hotkey_stop"=>{if let Some(c)=parse_combo(uq(v)){s.stop=c;}}
                "combo_shot"|"hotkey_shot"=>{if let Some(c)=parse_combo(uq(v)){s.shot=c;}}
                "combo_snip"|"hotkey_snip"=>{if let Some(c)=parse_combo(uq(v)){s.snip=c;}}
                "frame_x"=>fx=v.parse().ok(), "frame_y"=>fy=v.parse().ok(),
                "frame_w"=>fw=v.parse().ok(), "frame_h"=>fh=v.parse().ok(),
                "cam_round"=>{if let Some(b)=pb(v){s.cam_round=b;}}
                "cam_x"=>cx=v.parse().ok(), "cam_y"=>cy=v.parse().ok(),
                "cam_w"=>cw=v.parse().ok(), "cam_h"=>ch=v.parse().ok(),
                "bar_x"=>bx=v.parse().ok(), "bar_y"=>by=v.parse().ok(),
                _=>{}
            }
        }
        if let (Some(x),Some(y),Some(w),Some(h))=(fx,fy,fw,fh){if w>0&&h>0{s.frame=Some((x,y,w,h));}}
        if let (Some(x),Some(y),Some(w),Some(h))=(cx,cy,cw,ch){if w>0&&h>0{s.cam=Some((x,y,w,h));}}
        if let (Some(x),Some(y))=(bx,by){s.bar=Some((x,y));}
        s.fps=s.fps.clamp(1,60); s
    }
    pub fn load(p: &Path) -> Settings { match std::fs::read_to_string(p) { Ok(t)=>Settings::parse(&t), Err(_)=>Settings::default() } }
    pub fn render(&self) -> String {
        let mut o = String::with_capacity(1024);
        o.push_str("# RSC settings\n# Shortcuts: Ctrl/Shift/Alt/Win + key (F1-F24, letters, digits, PrintScreen)\n\n");
        o.push_str(&format!("fps = {}\n", self.fps));
        o.push_str(&format!("bitrate = {}  # 0 = auto\n", self.bitrate));
        o.push_str(&format!("sound_source = \"{}\"  # off|system|mic|both\n", self.sound.tag()));
        o.push_str(&format!("cursor = {}\n", self.cursor));
        o.push_str(&format!("glow = {}\n", self.glow));
        o.push_str(&format!("keys = {}\n", self.keys));
        o.push_str(&format!("shot_bg = \"{}\"  # snapshots\n", self.shot_bg.tag()));
        o.push_str(&format!("backdrop = \"{}\"  # export\n", self.export_bg.tag()));
        o.push_str(&format!("watermark = \"{}\"\n", self.watermark));
        o.push_str(&format!("edge = \"{}\"\n", self.edge.tag()));
        o.push_str(&format!("strip = \"{}\"  # \\n = newline\n", self.strip.replace('\n',"\\n")));
        o.push_str(&format!("strip_h = {}\n", self.strip_h));
        o.push_str(&format!("strip_on = {}\n", self.strip_on));
        o.push_str(&format!("zoom = {}\n", self.zoom));
        o.push_str(&format!("lang = \"{}\"\n", self.lang.tag()));
        o.push('\n');
        o.push_str(&format!("combo_rec = \"{}\"\n", self.rec));
        o.push_str(&format!("combo_pause = \"{}\"\n", self.pause));
        o.push_str(&format!("combo_stop = \"{}\"\n", self.stop));
        o.push_str(&format!("combo_shot = \"{}\"\n", self.shot));
        o.push_str(&format!("combo_snip = \"{}\"\n", self.snip));
        if let Some((x,y,w,h))=self.frame { o.push('\n'); o.push_str(&format!("frame_x={x}\nframe_y={y}\nframe_w={w}\nframe_h={h}\n")); }
        o.push('\n'); o.push_str(&format!("cam_round = {}\n", self.cam_round));
        if let Some((x,y,w,h))=self.cam { o.push_str(&format!("cam_x={x}\ncam_y={y}\ncam_w={w}\ncam_h={h}\n")); }
        if let Some((x,y))=self.bar { o.push_str(&format!("bar_x={x}\nbar_y={y}\n")); }
        o
    }
    pub fn save(&self, p: &Path) -> std::io::Result<()> { std::fs::write(p, self.render()) }
}

pub fn auto_bitrate(w: u32, h: u32, fps: u32) -> u32 {
    ((w as u64 * h as u64 * fps as u64) / 10_000).clamp(1_500, 40_000) as u32
}

#[cfg(test)]
mod tests { use super::*;
    #[test] fn roundtrip() { let s=Settings::default(); assert_eq!(Settings::parse(&s.render()),s); }
    #[test] fn combo() { assert_eq!(parse_combo("F9"),Some(Combo::plain(Vk::F(9)))); assert_eq!(parse_combo("ctrl+shift+r"),Some(Combo{ctrl:true,shift:true,alt:false,win:false,key:Vk::C(b'R')})); assert_eq!(parse_combo("F25"),None); }
}
