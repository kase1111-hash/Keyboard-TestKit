//! What the system is configured for: which layout and key legends
//!
//! No keyboard says which layout it has, so the configured language stands in
//! for it. The physical layout is a guess from the language (keyboards sold
//! for it), which Settings can correct and pressed keys do (see
//! [`KeyboardLayout::shown_by`]).

use super::layout::KeyboardLayout;
use super::legends::Legend;

/// The keyboard configuration of the system.
#[derive(Debug, Clone)]
pub struct SystemKeyboard {
    /// The physical layout keyboards for the first language mostly have
    pub layout: KeyboardLayout,
    /// Legends of the configured languages, the main one first
    pub legends: Vec<&'static Legend>,
    /// Whether anything was found; if not, a US keyboard is assumed
    pub configured: bool,
    /// The configured layouts that no table fits, by their xkb names. The
    /// legend of a Latin one is that of the layout it is a variant of.
    pub no_table: Vec<String>,
}

impl SystemKeyboard {
    /// Ask the system.
    pub fn detect() -> Self {
        Self::from_names(system_names())
    }

    fn from_names(names: Option<LayoutNames>) -> Self {
        let configured = names.is_some();
        let names = names.unwrap_or_default();
        let mut legends: Vec<&'static Legend> = Vec::new();
        let mut no_table = Vec::new();
        for id in &names.layouts {
            if let Some(legend) = Legend::for_xkb(id) {
                legends.push(legend);
                continue;
            }
            // (Letters of another script then say themselves that they
            // cannot be placed)
            if !Legend::other_script(id) {
                legends.extend(Legend::of_base_layout(id));
            }
            no_table.push(id.clone());
        }
        if legends.is_empty() {
            legends.push(Legend::us());
        }
        Self {
            layout: names.physical_layout(),
            legends,
            configured,
            no_table,
        }
    }
}

/// xkb names: the layouts as `layout` or `layout:variant`, and the model.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct LayoutNames {
    layouts: Vec<String>,
    model: String,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl LayoutNames {
    /// From xkb's comma-separated lists, which pair up by position.
    fn new(layouts: &str, variants: &str, model: &str) -> Self {
        let mut variants = variants.split(',').map(str::trim);
        let layouts = layouts
            .split(',')
            .map(|layout| (layout.trim(), variants.next().unwrap_or("")))
            .filter(|(layout, _)| !layout.is_empty() && *layout != "(unset)")
            .map(|(layout, variant)| match variant {
                "" => layout.to_string(),
                v => format!("{layout}:{v}"),
            })
            .collect();
        Self {
            layouts,
            model: model.trim().to_string(),
        }
    }

    fn single(layout: &str) -> Self {
        Self::new(layout, "", "")
    }

    /// Whether this may just be what a system says that was never told: no
    /// layout, or the default US one.
    fn may_be_default(&self) -> bool {
        self.layouts.first().is_none_or(|l| l == "us")
    }

    /// The physical layout of most keyboards sold for the main language.
    ///
    /// The model only says something when it names a layout: distributions
    /// set `pc105` on almost every install, US keyboards included. Where ANSI
    /// and ISO keyboards are both common (Netherlands, Russia, Israel,
    /// Greece, Canada), ANSI is assumed: pressing the ISO key corrects that,
    /// while nothing would correct the other mistake.
    fn physical_layout(&self) -> KeyboardLayout {
        const ISO: &[&str] = &[
            "gb", "uk", "ie", "de", "at", "ch", "fr", "be", "es", "latam", "it", "pt", "dk", "no",
            "se", "fi", "is", "fo", "ee", "hu", "si", "hr", "rs", "ba", "me", "mk", "al", "sk",
            "cz", "tr", "mt",
        ];
        let first = self.layouts.first().map(String::as_str).unwrap_or("");
        let country = first.split(':').next().unwrap_or("");
        let model = self.model.as_str();
        match country {
            "jp" => KeyboardLayout::Jis,
            "br" => KeyboardLayout::Abnt2,
            "kr" => KeyboardLayout::Ks,
            c if ISO.contains(&c) => KeyboardLayout::Iso,
            _ if model.contains("jp") || model.contains("jis") => KeyboardLayout::Jis,
            _ if model.contains("abnt2") => KeyboardLayout::Abnt2,
            _ if model.contains("102") || model.contains("iso") => KeyboardLayout::Iso,
            _ => KeyboardLayout::Ansi,
        }
    }
}

/// Output of a command, if it ran and succeeded.
fn output_of(command: &str, args: &[&str]) -> Option<(String, String)> {
    let output = std::process::Command::new(command)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    output.status.success().then(|| {
        (
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    })
}

/// The configured layouts, from whichever part of a Linux system knows.
///
/// In a Wayland session `setxkbmap` asks Xwayland, which says "us" whatever
/// is configured, and sudo hides that it is one: its "us" is taken only if
/// nothing else says otherwise.
#[cfg(target_os = "linux")]
fn system_names() -> Option<LayoutNames> {
    let env = |name: &str| std::env::var(name).unwrap_or_default();
    let mut sources: Vec<LayoutNames> = Vec::new();
    if let Some((out, err)) = output_of("setxkbmap", &["-query"]) {
        let names = parse_setxkbmap(&out);
        let sure = env("WAYLAND_DISPLAY").is_empty()
            && env("XDG_SESSION_TYPE") != "wayland"
            && env("SUDO_USER").is_empty()
            && !err.contains("Xwayland");
        if sure || !names.may_be_default() {
            return Some(names);
        }
        sources.push(names);
    }
    if env("XDG_CURRENT_DESKTOP").contains("GNOME") {
        for key in ["mru-sources", "sources"] {
            let args = ["get", "org.gnome.desktop.input-sources", key];
            sources.extend(output_of("gsettings", &args).and_then(|(out, _)| parse_gnome(&out)));
        }
    }
    // KDE Plasma, also read for the user behind sudo
    if let Some(contents) = crate::config::platform_config_dir()
        .and_then(|dir| std::fs::read_to_string(dir.join("kxkbrc")).ok())
    {
        sources.push(parse_kde(&contents));
    }
    if let Ok(contents) = std::fs::read_to_string("/etc/default/keyboard") {
        sources.push(parse_keyboard_config(&contents));
    }
    if let Some((out, _)) = output_of("localectl", &["status"]) {
        sources.extend(parse_localectl(&out));
    }
    if let Ok(contents) = std::fs::read_to_string("/etc/vconsole.conf") {
        sources.push(parse_vconsole(&contents));
    }
    choose(sources)
}

/// The first source that names a layout other than the default, or else the
/// first that names any.
#[cfg(any(target_os = "linux", test))]
fn choose(sources: Vec<LayoutNames>) -> Option<LayoutNames> {
    let pick = sources
        .iter()
        .position(|s| !s.may_be_default())
        .or_else(|| sources.iter().position(|s| !s.layouts.is_empty()))?;
    sources.into_iter().nth(pick)
}

/// The value of the first `name<separator>value` line, unquoted.
#[cfg(any(target_os = "linux", test))]
fn field<'a>(text: &'a str, name: &str) -> &'a str {
    text.lines()
        .find_map(|l| l.trim().strip_prefix(name))
        .map(|v| v.trim().trim_matches(['"', '\'']))
        .unwrap_or("")
}

/// `setxkbmap -query`: "model:  pc105\nlayout:  de,us\nvariant:  ,intl".
#[cfg(any(target_os = "linux", test))]
fn parse_setxkbmap(output: &str) -> LayoutNames {
    LayoutNames::new(
        field(output, "layout:"),
        field(output, "variant:"),
        field(output, "model:"),
    )
}

/// /etc/default/keyboard: `XKBMODEL="pc105"`, `XKBLAYOUT="gb"`.
#[cfg(any(target_os = "linux", test))]
fn parse_keyboard_config(contents: &str) -> LayoutNames {
    LayoutNames::new(
        field(contents, "XKBLAYOUT="),
        field(contents, "XKBVARIANT="),
        field(contents, "XKBMODEL="),
    )
}

/// `localectl status`: the X11 layout, then the console keymap.
#[cfg(any(target_os = "linux", test))]
fn parse_localectl(output: &str) -> [LayoutNames; 2] {
    [
        LayoutNames::new(
            field(output, "X11 Layout:"),
            field(output, "X11 Variant:"),
            field(output, "X11 Model:"),
        ),
        LayoutNames::single(&console_keymap(field(output, "VC Keymap:"))),
    ]
}

/// /etc/vconsole.conf: `KEYMAP=de-latin1`.
#[cfg(any(target_os = "linux", test))]
fn parse_vconsole(contents: &str) -> LayoutNames {
    LayoutNames::single(&console_keymap(field(contents, "KEYMAP=")))
}

/// The xkb layout of a console keymap such as `de-latin1-nodeadkeys`.
///
/// What follows the language mostly names an encoding or says something about
/// accent keys. Anything else may be a variant like `fr-bepo` or `no-dvorak`.
#[cfg(any(target_os = "linux", test))]
fn console_keymap(name: &str) -> String {
    const SAME_KEYS: &[&str] = &[
        "abnt",
        "abnt2",
        "acentos",
        "deadkeys",
        "euro",
        "nodeadkeys",
        "pc",
        "qwertz",
        "utf",
        "utf8",
        "ws",
        "8",
    ];
    let same_keys = |part: &str| {
        let part = part.to_ascii_lowercase();
        let encoding = ["lat", "cp", "iso", "ir"]
            .iter()
            .any(|e| part.starts_with(e));
        encoding || SAME_KEYS.contains(&part.as_str())
    };
    match name {
        "dvorak-programmer" => return "us:dvp".to_string(),
        "cz-lat2" | "cz-lat2-prog" => return "cz:qwerty".to_string(),
        "sk-prog-qwerty" => return "sk:qwerty".to_string(),
        _ => {}
    }
    let mut parts = name.split(['-', '.']);
    let layout = xkb_layout(parts.next().unwrap_or(""));
    let variant: Vec<&str> = parts.filter(|part| !same_keys(part)).collect();
    match variant.join("-").as_str() {
        "" => layout.to_string(),
        v if layout.contains(':') => format!("{layout}-{v}"),
        v => format!("{layout}:{v}"),
    }
}

/// The xkb name of the layout a console keymap's name starts with.
#[cfg(any(target_os = "linux", test))]
fn xkb_layout(name: &str) -> &str {
    match name {
        "uk" => "gb",
        "sv" => "se",
        "la" => "latam",
        "sg" | "de_CH" => "ch",
        "fr_CH" => "ch:fr",
        "cf" => "ca",
        "trq" => "tr",
        "trf" => "tr:f",
        "jp106" => "jp",
        "pl1" | "pl2" | "pl3" | "pl4" => "pl",
        "ru1" | "ru2" | "ru3" | "ru4" | "ruwin_alt" | "ruwin_ctrl" => "ru",
        "bg_bds" => "bg",
        "bg_pho" => "bg:phonetic",
        "hu101" => "hu:qwerty",
        "dvorak" => "us:dvorak",
        "colemak" => "us:colemak",
        other => other,
    }
}

/// KDE's kxkbrc: `Use=true`, `LayoutList=de,us`, `VariantList=nodeadkeys,`.
/// Without `Use`, Plasma leaves the layout to the system.
#[cfg(any(target_os = "linux", test))]
fn parse_kde(contents: &str) -> LayoutNames {
    if field(contents, "Use=") != "true" {
        return LayoutNames::default();
    }
    LayoutNames::new(
        field(contents, "LayoutList="),
        field(contents, "VariantList="),
        field(contents, "Model="),
    )
}

/// GNOME's list of input sources: `[('xkb', 'cz+qwerty'), ('xkb', 'us')]`.
#[cfg(any(target_os = "linux", test))]
fn parse_gnome(output: &str) -> Option<LayoutNames> {
    let layouts: Vec<String> = output
        .split('(')
        .filter_map(|source| {
            source
                .split('\'')
                .nth(3)
                .filter(|_| source.contains("'xkb'"))
        })
        .map(|id| id.replace('+', ":"))
        .collect();
    (!layouts.is_empty()).then(|| LayoutNames {
        layouts,
        model: String::new(),
    })
}

/// The input source macOS types with, e.g. `com.apple.keylayout.German`.
#[cfg(target_os = "macos")]
fn system_names() -> Option<LayoutNames> {
    let args = [
        "read",
        "com.apple.HIToolbox",
        "AppleCurrentKeyboardLayoutInputSourceID",
    ];
    parse_apple(&output_of("defaults", &args)?.0)
}

#[cfg(any(target_os = "macos", test))]
fn parse_apple(source: &str) -> Option<LayoutNames> {
    let name = source.trim().strip_prefix("com.apple.keylayout.")?;
    let name = name.trim_end_matches("-PC").trim_end_matches("-ISO");
    let id = match name {
        "US" | "ABC" | "USInternational" | "Australian" => "us",
        "British" | "Irish" => "gb",
        "German" | "ABC-QWERTZ" | "Austrian" => "de",
        "French" | "ABC-AZERTY" | "French-numerical" => "fr",
        "SwissGerman" => "ch",
        "SwissFrench" => "ch:fr",
        "Belgian" => "be",
        "Spanish" => "es",
        "LatinAmerican" => "latam",
        "Italian" | "Italian-Pro" => "it",
        "Portuguese" => "pt",
        "Brazilian" | "Brazilian-ABNT2" => "br",
        "Danish" => "dk",
        "Norwegian" => "no",
        "Swedish" | "Swedish-Pro" => "se",
        "Finnish" => "fi",
        "Icelandic" => "is",
        "Czech" => "cz",
        "Czech-QWERTY" => "cz:qwerty",
        "Slovak" => "sk",
        "Slovak-QWERTY" => "sk:qwerty",
        "Hungarian" => "hu",
        "Slovenian" | "Croatian" => "si",
        "Turkish" => "tr:f",
        "Turkish-QWERTY" => "tr",
        "Canadian-CSA" => "ca:multix",
        "Russian" | "RussianWin" => "ru",
        "Ukrainian" => "ua",
        "Greek" => "gr",
        "Hebrew" => "il",
        "Dvorak" => "us:dvorak",
        "Colemak" => "us:colemak",
        _ => return None,
    };
    Some(LayoutNames::single(id))
}

/// The first keyboard layout of the Windows user.
#[cfg(target_os = "windows")]
fn system_names() -> Option<LayoutNames> {
    let args = ["query", r"HKCU\Keyboard Layout\Preload", "/v", "1"];
    parse_windows(&output_of("reg", &args)?.0)
}

/// `reg query` output: "    1    REG_SZ    00000407". The last four digits
/// are the language, those before them say which of its layouts it is.
#[cfg(any(target_os = "windows", test))]
fn parse_windows(output: &str) -> Option<LayoutNames> {
    let value = output
        .lines()
        .find_map(|l| l.split("REG_SZ").nth(1))?
        .trim();
    let number = u32::from_str_radix(value, 16).ok()?;
    let known = match number {
        0x0001_0409 => "us:dvorak",
        0x0002_0409 => "us:intl",
        0x0001_0405 => "cz:qwerty",
        0x0001_041B => "sk:qwerty",
        0x0001_041F => "tr:f",
        0x0001_0416 => "br",
        0x0001_080C => "be",
        0x0002_0422 => "ua",
        0x0001_1009 => "ca:multix",
        0x0000_0C0C => "ca:fr-legacy",
        _ => "",
    };
    if !known.is_empty() {
        return Some(LayoutNames::single(known));
    }
    let language = number & 0xFFFF;
    let id = match language {
        0x0409 | 0x0C09 | 0x1409 => "us",
        0x0809 | 0x1809 => "gb",
        0x0407 | 0x0C07 | 0x1007 => "de",
        0x0807 => "ch",
        0x100C => "ch:fr",
        0x040C => "fr",
        0x080C | 0x0813 => "be",
        0x040A | 0x0C0A => "es",
        0x080A => "latam",
        0x0410 => "it",
        0x0816 => "pt",
        0x0416 => "br",
        0x0406 => "dk",
        0x0414 => "no",
        0x041D => "se",
        0x040B => "fi",
        0x040F => "is",
        0x0405 => "cz",
        0x041B => "sk",
        0x040E => "hu",
        0x0424 | 0x041A => "si",
        0x0415 => "pl",
        0x0418 => "ro",
        0x041F => "tr",
        0x1009 => "ca",
        0x0419 => "ru",
        0x0422 => "ua",
        0x0402 => "bg",
        0x0408 => "gr",
        0x040D => "il",
        0x0411 => "jp",
        0x0412 => "kr",
        _ => return None,
    };
    // (An input method, E0.., uses the language's own layout)
    Some(LayoutNames::single(&match number >> 16 {
        0 | 0xE000..=0xEFFF => id.to_string(),
        _ => format!("{id}:{value}"),
    }))
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn system_names() -> Option<LayoutNames> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use KeyboardLayout as L;

    fn physical(layout: &str, model: &str) -> L {
        LayoutNames::new(layout, "", model).physical_layout()
    }

    #[test]
    fn language_decides_the_physical_layout() {
        for (layout, expected) in [
            ("us", L::Ansi),
            ("gb", L::Iso),
            ("de", L::Iso),
            ("jp", L::Jis),
            ("br", L::Abnt2),
            ("kr", L::Ks),
            // Sold on ANSI keyboards
            ("pl", L::Ansi),
            ("cn", L::Ansi),
            ("th", L::Ansi),
            // Both are common
            ("nl", L::Ansi),
            ("ru", L::Ansi),
        ] {
            // pc105 is what distributions set for every keyboard
            assert_eq!(physical(layout, "pc105"), expected, "{layout}");
        }
        assert_eq!(physical("de,us", "pc105"), L::Iso);
        assert_eq!(physical("us,de", "pc105"), L::Ansi);
    }

    #[test]
    fn model_decides_only_when_it_names_a_layout() {
        assert_eq!(physical("", "pc105"), L::Ansi);
        assert_eq!(physical("us", "pc102"), L::Iso);
        assert_eq!(physical("", "jp106"), L::Jis);
        assert_eq!(physical("us", "abnt2"), L::Abnt2);
        assert_eq!(physical("gb", "pc104"), L::Iso);
    }

    #[test]
    fn setxkbmap_output_is_read() {
        let out = "rules:      evdev\nmodel:      pc105\nlayout:     de,cz\nvariant:    ,qwerty\n";
        let names = parse_setxkbmap(out);
        assert_eq!(names.layouts, ["de", "cz:qwerty"]);
        assert_eq!(names.model, "pc105");
        let system = SystemKeyboard::from_names(Some(names));
        assert_eq!(system.layout, L::Iso);
        let legends: Vec<&str> = system.legends.iter().map(|l| l.name).collect();
        assert_eq!(legends, ["German", "Czech (QWERTY)"]);
    }

    #[test]
    fn keyboard_config_file_is_read() {
        // XKBMODEL comes first; it must not decide alone
        let us = "XKBMODEL=\"pc105\"\nXKBLAYOUT=\"us\"\nXKBVARIANT=\"\"\n";
        assert_eq!(parse_keyboard_config(us).physical_layout(), L::Ansi);
        let jp = "XKBMODEL=\"jp106\"\nXKBLAYOUT=\"jp\"\n";
        assert_eq!(parse_keyboard_config(jp).physical_layout(), L::Jis);
        let gb = "XKBMODEL='pc105'\nXKBLAYOUT='gb'\n";
        assert_eq!(parse_keyboard_config(gb).layouts, ["gb"]);
    }

    #[test]
    fn localectl_falls_back_to_the_console_keymap() {
        let out = "   System Locale: LANG=en_US.UTF-8\n       VC Keymap: de-latin1\n      \
                   X11 Layout: (unset)\n";
        let picked = choose(parse_localectl(out).into()).unwrap();
        assert_eq!(picked.layouts, ["de"]);
        let out = "    VC Keymap: us\n   X11 Layout: fr\n    X11 Model: pc105\n";
        assert_eq!(choose(parse_localectl(out).into()).unwrap().layouts, ["fr"]);
    }

    #[test]
    fn console_keymaps_name_their_layout() {
        for (keymap, layout) in [
            ("KEYMAP=uk\n", "gb"),
            ("KEYMAP=\"sv-latin1\"\n", "se"),
            ("KEYMAP=br-abnt2\nFONT=x\n", "br"),
            ("KEYMAP=jp106\n", "jp"),
        ] {
            assert_eq!(parse_vconsole(keymap).layouts, [layout]);
        }
        assert!(parse_vconsole("FONT=x\n").layouts.is_empty());
    }

    #[test]
    fn a_default_us_answer_does_not_outweigh_a_configured_layout() {
        // Xwayland says "us" while the system is set to German
        let xwayland = parse_setxkbmap("model: pc105\nlayout: us\n");
        let german = parse_keyboard_config("XKBLAYOUT=\"de\"\n");
        let sources = vec![xwayland.clone(), LayoutNames::default(), german];
        assert_eq!(choose(sources).unwrap().layouts, ["de"]);
        let sources = vec![LayoutNames::default(), xwayland];
        assert_eq!(choose(sources).unwrap().layouts, ["us"]);
        assert_eq!(choose(vec![LayoutNames::default()]), None);
    }

    #[test]
    fn gnome_input_sources_are_read() {
        let out = "[('xkb', 'cz+qwerty'), ('ibus', 'anthy'), ('xkb', 'us')]\n";
        assert_eq!(parse_gnome(out).unwrap().layouts, ["cz:qwerty", "us"]);
        assert_eq!(parse_gnome("@a(ss) []\n"), None);
    }

    #[test]
    fn kde_layouts_are_read_if_they_are_in_use() {
        let rc = "[Layout]\nLayoutList=fr,us\nModel=pc105\nUse=true\nVariantList=oss,\n";
        assert_eq!(parse_kde(rc).layouts, ["fr:oss", "us"]);
        let rc = "[Layout]\nLayoutList=fr\nUse=false\n";
        assert!(parse_kde(rc).layouts.is_empty());
    }

    #[test]
    fn macos_and_windows_layouts_are_read() {
        let id = |names: Option<LayoutNames>| names.map(|n| n.layouts.join(","));
        let de = Some("de".to_string());
        assert_eq!(id(parse_apple("com.apple.keylayout.German\n")), de);
        assert_eq!(
            id(parse_apple("com.apple.keylayout.Swedish-Pro")).as_deref(),
            Some("se")
        );
        assert_eq!(id(parse_apple("com.apple.keylayout.Tibetan")), None);
        let out = "\r\nHKEY_CURRENT_USER\\Keyboard Layout\\Preload\r\n    1    REG_SZ    00000407\r\n\r\n";
        assert_eq!(id(parse_windows(out)), de);
        // Which of the language's layouts it is is in the upper half
        let out = "    1    REG_SZ    00010409\r\n";
        assert_eq!(id(parse_windows(out)).as_deref(), Some("us:dvorak"));
        assert_eq!(id(parse_windows("")), None);
    }

    #[test]
    fn nothing_configured_is_a_us_keyboard_and_says_so() {
        let system = SystemKeyboard::from_names(None);
        assert!(!system.configured);
        assert_eq!(system.layout, L::Ansi);
        assert_eq!(system.legends[0].name, "US");
    }

    #[test]
    fn a_variant_without_a_table_is_not_taken_for_its_layout() {
        let system = |layouts: &str, variants: &str| {
            let names = LayoutNames::new(layouts, variants, "pc105");
            let system = SystemKeyboard::from_names(Some(names));
            let legends: Vec<&str> = system.legends.iter().map(|l| l.id()).collect();
            (legends, system.no_table)
        };
        let none: Vec<String> = Vec::new();
        assert_eq!(
            system("us,bg", ",phonetic"),
            (vec!["us", "bg:phonetic"], none.clone())
        );
        // The same keys as the layout itself, or as another one
        for (layout, variant, legend) in [
            ("de", "nodeadkeys", "de"),
            ("de", "mac", "de"),
            ("us", "intl", "us"),
            ("ch", "fr_nodeadkeys", "ch:fr"),
            ("cz", "winkeys-qwerty", "cz:qwerty"),
            ("ba", "us", "rs:latinyz"),
            ("de", "us", "us"),
        ] {
            assert_eq!(
                system(layout, variant),
                (vec![legend], none.clone()),
                "{layout}:{variant}"
            );
        }
        // Not those of its layout: that is only what is printed on the keys
        assert_eq!(
            system("fr", "ergol"),
            (vec!["fr"], vec!["fr:ergol".to_string()])
        );
        assert_eq!(system("nl", ""), (vec!["us"], vec!["nl".to_string()]));
        // Another script: its letters cannot be placed at all
        let bekl = vec!["bg:bekl".to_string()];
        assert_eq!(system("us,bg", ",bekl"), (vec!["us"], bekl));
        let polytonic = vec!["gr:polytonic".to_string()];
        assert_eq!(system("gr", "polytonic"), (vec!["us"], polytonic));
    }

    #[test]
    fn console_and_windows_variants_are_not_dropped() {
        for (keymap, layout) in [
            ("de-latin1-nodeadkeys", "de"),
            ("us-acentos", "us"),
            ("ruwin_alt-UTF-8", "ru"),
            ("fr-latin9", "fr"),
            ("fr-bepo", "fr:bepo"),
            ("no-dvorak", "no:dvorak"),
            ("sk-qwerty", "sk:qwerty"),
            ("sk-qwertz", "sk"),
            ("bg_pho-utf8", "bg:phonetic"),
            ("dvorak", "us:dvorak"),
            ("dvorak-programmer", "us:dvp"),
            ("dvorak-l", "us:dvorak-l"),
        ] {
            assert_eq!(console_keymap(keymap), layout, "{keymap}");
        }
        assert_eq!(Legend::for_xkb("no:dvorak"), None);
        for (klid, layout) in [
            ("00000409", "us"),
            ("00020409", "us:intl"),
            ("00030409", "us:00030409"),
            ("0001041F", "tr:f"),
            ("E0010411", "jp"),
            ("00010419", "ru:00010419"),
        ] {
            let names = parse_windows(&format!("    1    REG_SZ    {klid}\r\n")).unwrap();
            assert_eq!(names.layouts, [layout], "{klid}");
        }
        assert_eq!(Legend::for_xkb("us:00030409"), None);
        assert!(Legend::other_script("ru:00010419") && !Legend::other_script("us:00030409"));
    }
}
