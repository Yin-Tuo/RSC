//! Keyboard table for the key-badge overlay.
pub struct Kd { pub vk: u32, pub label: &'static str, pub mod_: bool }
macro_rules! kds { ($(($vk:literal,$lb:literal,$m:literal),)* $(,)?) => { &[ $(Kd{vk:$vk,label:$lb,mod_:$m}),* ] }; }
pub const WATCHED: &[Kd] = kds![
    (0x11,"Ctrl",true),(0x10,"Shift",true),(0x12,"Alt",true),(0x5B,"Win",true),(0x5C,"Win",true),
    (0x41,"A",false),(0x42,"B",false),(0x43,"C",false),(0x44,"D",false),(0x45,"E",false),(0x46,"F",false),
    (0x47,"G",false),(0x48,"H",false),(0x49,"I",false),(0x4A,"J",false),(0x4B,"K",false),(0x4C,"L",false),
    (0x4D,"M",false),(0x4E,"N",false),(0x4F,"O",false),(0x50,"P",false),(0x51,"Q",false),(0x52,"R",false),
    (0x53,"S",false),(0x54,"T",false),(0x55,"U",false),(0x56,"V",false),(0x57,"W",false),(0x58,"X",false),
    (0x59,"Y",false),(0x5A,"Z",false),
    (0x30,"0",false),(0x31,"1",false),(0x32,"2",false),(0x33,"3",false),(0x34,"4",false),(0x35,"5",false),
    (0x36,"6",false),(0x37,"7",false),(0x38,"8",false),(0x39,"9",false),
    (0x08,"Backspace",false),(0x09,"Tab",false),(0x0D,"Enter",false),(0x14,"Caps",false),(0x1B,"Esc",false),
    (0x20,"Space",false),(0x21,"PgUp",false),(0x22,"PgDn",false),(0x23,"End",false),(0x24,"Home",false),
    (0x25,"←",false),(0x26,"↑",false),(0x27,"→",false),(0x28,"↓",false),(0x2D,"Ins",false),(0x2E,"Del",false),
    (0x70,"F1",false),(0x71,"F2",false),(0x72,"F3",false),(0x73,"F4",false),(0x74,"F5",false),(0x75,"F6",false),
    (0x76,"F7",false),(0x77,"F8",false),(0x78,"F9",false),(0x79,"F10",false),(0x7A,"F11",false),(0x7B,"F12",false),
    (0xBA,";",false),(0xBB,"=",false),(0xBC,",",false),(0xBD,"-",false),(0xBE,".",false),(0xBF,"/",false),
    (0xC0,"`",false),(0xDB,"[",false),(0xDC,"\\",false),(0xDD,"]",false),(0xDE,"'",false),
];
pub fn label(vk: u32) -> Option<&'static str> { WATCHED.iter().find(|k| k.vk == vk).map(|k| k.label) }
pub fn combo_name(held: &[u32], key: u32) -> String {
    let mut p: Vec<&str> = Vec::new();
    for (mvk, nm) in [(0x11u32,"Ctrl"),(0x10,"Shift"),(0x12,"Alt")] { if held.contains(&mvk) { p.push(nm); } }
    if held.contains(&0x5B) || held.contains(&0x5C) { p.push("Win"); }
    if let Some(nm) = label(key) { p.push(nm); }
    p.join("+")
}
