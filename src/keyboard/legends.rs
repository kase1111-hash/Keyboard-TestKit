//! What is printed on the keys
//!
//! A scancode stands for a position, and [`super::keymap`] names positions as
//! on a US keyboard. A German user whose "Y" key is dead must not be told to
//! replace "Z", so key names and the keyboard drawing go through the
//! [`Legend`] of the configured language. The same tables tell which key
//! typed a character, for terminals that report characters instead of keys.
//!
//! The tables are the unshifted and shifted characters of the xkb layouts,
//! with accents for the dead keys.

use super::keymap;
use super::KeyCode;
use std::borrow::Cow;
use std::cell::Cell;

/// The keys the tables cover, in the order of their characters: number row,
/// Q row, home row with key 43, bottom row, then the keys only ISO (86),
/// JIS and ABNT2 (89) and JIS (124) keyboards have.
const POSITIONS: [u16; 50] = [
    41, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, // number row
    16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, // Q row
    30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 43, // home row
    44, 45, 46, 47, 48, 49, 50, 51, 52, 53, // bottom row
    86, 89, 124,
];
/// The key between left Shift and Z
const ISO_KEY: u16 = 86;

/// The characters of one keyboard language.
#[derive(Debug, PartialEq, Eq)]
pub struct Legend {
    /// Name of the language, for display
    pub name: &'static str,
    /// The xkb layouts (`layout` or `layout:variant`) it belongs to
    xkb: &'static [&'static str],
    /// Keyboards are sold with this printed on them. The others are layouts
    /// people use on a US keyboard, or national letters printed next to the
    /// US ones: there, the US names are the ones to look for.
    printed: bool,
    /// Characters of [`POSITIONS`] without Shift; a space where there is none
    plain: &'static str,
    /// Characters with Shift
    shifted: &'static str,
}

thread_local! {
    /// The legend key names follow. Set once at startup (and by Settings) on
    /// the thread that draws; every thread starts with the US one.
    static ACTIVE: Cell<&'static Legend> = const { Cell::new(&LEGENDS[0]) };
}

impl Legend {
    /// The US legend, which key names follow unless told otherwise.
    pub fn us() -> &'static Legend {
        &LEGENDS[0]
    }

    /// The legend key names follow on this thread.
    pub fn active() -> &'static Legend {
        ACTIVE.get()
    }

    /// Make key names on this thread follow the legend.
    pub fn activate(&'static self) {
        ACTIVE.set(self);
    }

    /// The legends keyboards are sold with, in the order Settings steps
    /// through them.
    pub fn printed() -> impl Iterator<Item = &'static Legend> {
        LEGENDS.iter().filter(|l| l.printed)
    }

    /// Every legend there is a table for, also those no keyboard is sold with.
    pub fn known() -> impl Iterator<Item = &'static Legend> {
        LEGENDS.iter()
    }

    /// The keys that type a character other than a space.
    pub fn typing_keys() -> impl Iterator<Item = KeyCode> {
        POSITIONS.iter().copied().map(KeyCode)
    }

    /// The legend of an xkb layout: `de`, or `cz:qwerty` for a variant.
    ///
    /// `None` for one that no table fits: a variant may have every letter
    /// elsewhere, so it does not count as its layout unless it is known to
    /// type the same (see [`SAME_AS`]).
    pub fn for_xkb(id: &str) -> Option<&'static Legend> {
        let id = id.trim().to_ascii_lowercase();
        let same = SAME_AS
            .iter()
            .find(|(_, ids)| ids.split(' ').any(|same| same == id));
        let id = same.map_or(id.as_str(), |(own, _)| own);
        LEGENDS.iter().find(|l| l.xkb.contains(&id))
    }

    /// What keyboards for an xkb layout most likely have on them, if no
    /// table fits it: what is on those for the layout it is a variant of.
    pub fn of_base_layout(id: &str) -> Option<&'static Legend> {
        Self::for_xkb(id.split(':').next()?)
    }

    /// Whether an xkb layout no table fits is for a script other than Latin.
    /// False unless that is certain.
    pub fn other_script(id: &str) -> bool {
        const LAYOUTS: &str =
            "af am ara bd bg bt by et ge gn gr il in ir kg kh kz la lk ma mk mm mn mv my np pk rs ru \
             th tj tz ua uz";
        const LATIN: &str =
            "in:iipa in:tamilnet_tab in:tamilnet_tscii ir:ku ir:ku_f lk:tam_tab lk:us \
                             ru:ruchey_en ua:crh ua:crh_f";
        let id = id.trim().to_ascii_lowercase();
        let layout = id.split(':').next().unwrap_or_default();
        LAYOUTS.split(' ').any(|l| l == layout)
            && !id.contains("latin")
            && !LATIN.split(' ').any(|l| l == id)
    }

    /// The id to save in config.toml.
    pub fn id(&self) -> &'static str {
        self.xkb[0]
    }

    /// Whether keyboards are sold with the legend's own characters on the
    /// keys. If not, those of another one are what to look for.
    pub fn is_printed(&self) -> bool {
        self.printed
    }

    /// The characters of a key without and with Shift.
    pub fn chars(&self, key: KeyCode) -> Option<(char, char)> {
        let i = POSITIONS.iter().position(|p| *p == key.0)?;
        Some((self.plain.chars().nth(i)?, self.shifted.chars().nth(i)?))
    }

    /// The character to know the key by, if a keyboard with this legend has
    /// something else than a US one there.
    fn cap(&self, key: KeyCode) -> Option<char> {
        if !self.printed {
            let (_, on) = USED_ON.iter().find(|(id, _)| *id == self.id())?;
            return Self::for_xkb(on)?.cap(key);
        }
        if std::ptr::eq(self, Self::us()) {
            return None;
        }
        let (plain, shifted) = self.chars(key)?;
        if plain == ' ' || Self::us().chars(key).is_some_and(|(us, _)| us == plain) {
            return None;
        }
        // Letters are printed as capitals, and the digits of French and Czech
        // keyboards are on the Shift level of the number row
        let letter = plain.is_alphabetic() && shifted.is_alphabetic();
        Some(if letter || shifted.is_ascii_digit() {
            shifted
        } else {
            plain
        })
    }

    /// Name of a key: what is printed on it.
    pub fn key_name(&self, key: KeyCode) -> Cow<'static, str> {
        match self.cap(key) {
            Some(c) => char_name(c),
            None => keymap::position_name(key),
        }
    }

    /// Short label for the keyboard drawing, where it differs from the US one.
    pub fn key_label(&self, key: KeyCode) -> Option<String> {
        self.cap(key).map(String::from)
    }

    /// The key that types `c`. `shift` is whether Shift was down, if known.
    ///
    /// Characters typed with AltGr are not in the tables.
    pub fn key_for_char(&self, c: char, shift: Option<bool>) -> Option<KeyCode> {
        if c == ' ' {
            return None;
        }
        let find = |table: &str, c: char| {
            table
                .chars()
                .position(|t| t == c)
                .map(|i| KeyCode(POSITIONS[i]))
        };
        // Caps Lock types the capital of any letter. (That of the micro sign
        // of a Belgian keyboard is the Greek one)
        let mut lower = c.to_lowercase();
        let lower = lower.next().filter(|_| lower.next().is_none());
        let lower = lower.map(|l| {
            if l == 'μ' && !self.plain.contains(l) {
                'µ'
            } else {
                l
            }
        });
        let plain = find(self.plain, c).or_else(|| find(self.plain, lower?));
        let shifted = find(self.shifted, c);
        match (plain, shifted) {
            // One of two keys with the same capital: W and S of a Greek
            // keyboard both have a capital sigma, and S is the sigma
            (Some(p), Some(_)) if self.chars(p).is_some_and(|(_, capital)| capital == c) => Some(p),
            (Some(p), Some(s)) if p != s => Some(match shift {
                Some(true) => s,
                Some(false) => p,
                // Not every keyboard has the ISO key
                None if p.0 == ISO_KEY => s,
                None => p,
            }),
            (plain, shifted) => plain.or(shifted),
        }
    }
}

/// How a name is written for a character that has one on a US keyboard.
fn char_name(c: char) -> Cow<'static, str> {
    let us = Legend::us();
    match us.plain.chars().position(|p| p == c) {
        Some(i) if POSITIONS[i] != ISO_KEY => keymap::position_name(KeyCode(POSITIONS[i])),
        _ => Cow::Owned(c.to_string()),
    }
}

/// Keyboards that layouts nobody sells keyboards for are used on, where that
/// is not a US one.
const USED_ON: &[(&str, &str)] = &[
    ("cz:qwerty_bksl", "cz:qwerty"),
    ("sk:qwerty_bksl", "sk:qwerty"),
    ("de:neo", "de"),
    ("de:qwerty", "de"),
    ("fr:bepo", "fr"),
    ("fr:latin9", "fr"),
    ("fr:afnor", "fr"),
    ("fo", "dk"),
    ("mt", "gb"),
    ("gb:dvorak", "gb"),
    ("es:dvorak", "es"),
    ("br:nodeadkeys", "br"),
    ("latam:nodeadkeys", "latam"),
    ("lt:ibm", "lt"),
];

/// Other xkb layouts and variants that type the same characters without
/// Shift as one there is a table for (they differ in accent keys, in what
/// AltGr types or on the key next to the left Shift). From xkeyboard-config
/// 2.41, whose layouts and variants were all compared with the tables.
const SAME_AS: &[(&str, &str)] = &[
    (
        "us",
        "md iq:ku_alt ma:rif sy:ku_alt ml:us-mac ml:us-intl by:latin \
         dz:qwerty-us-deadkeys cn:altgr-pinyin hr:us nl:us nl:mac gh:generic nz:mao \
         us:euro us:intl us:alt-intl us:altgr-intl us:mac us:symbolic us:olpc2 us:hbs \
         ee:us fr:us ca:eng de:us de:dsb in:eng it:us kr:kr104 lt:us mt:alt-us \
         ir:ku_alt pl:legacy pl:csb pl:szl ru:cv_latin se:us tm:alt tr:alt tr:ku_alt \
         ua:crh_alt",
    ),
    (
        "gb",
        "dz:qwerty-gb-deadkeys gb:extd gb:intl gb:gla gb:pl ie:unicodeexpert \
         ie:clogaelach mt:alt-gb",
    ),
    (
        "de",
        "de:deadacute de:deadgraveacute de:deadtilde de:nodeadkeys de:e1 de:e2 de:t3 \
         de:mac de:mac_nodeadkeys de:dsb_qwertz de:ro de:ro_nodeadkeys de:tr \
         at:nodeadkeys at:mac",
    ),
    ("ch", "ch:de_nodeadkeys ch:de_mac ch:legacy"),
    ("ch:fr", "ch:fr_nodeadkeys ch:fr_mac"),
    (
        "fr",
        "ml dz tg ma:french ml:fr-oss dz:azerty-deadkeys cm:french fr:nodeadkeys fr:oss \
         fr:oss_nodeadkeys fr:oss_latin9 fr:azerty fr:oci",
    ),
    (
        "be",
        "be:oss be:oss_latin9 be:iso-alternate be:nodeadkeys be:wang",
    ),
    ("es", "es:nodeadkeys es:deadtilde es:winkeys es:ast es:cat"),
    ("latam", "latam:deadtilde"),
    ("it", "it:nodeadkeys it:winkeys it:ibm it:fur it:scn"),
    ("pt", "pt:nodeadkeys"),
    ("br", "br:thinkpad"),
    (
        "dk",
        "dk:nodeadkeys dk:winkeys dk:mac dk:mac_nodeadkeys fo:nodeadkeys",
    ),
    ("no", "no:nodeadkeys no:winkeys"),
    (
        "se",
        "fi:winkeys fi:classic fi:nodeadkeys fi:mac se:nodeadkeys se:mac",
    ),
    ("is", "is:mac"),
    ("lv", "lv:apostrophe lv:tilde"),
    ("cz", "cz:winkeys"),
    ("cz:qwerty", "cz:winkeys-qwerty"),
    (
        "hu",
        "hu:standard hu:nodeadkeys hu:102_qwertz_comma_dead hu:102_qwertz_comma_nodead \
         hu:102_qwertz_dot_dead hu:102_qwertz_dot_nodead",
    ),
    ("si", "si:alternatequotes"),
    (
        "rs:latin",
        "ba:alternatequotes hr:alternatequotes me:latinalternatequotes \
         rs:latinalternatequotes",
    ),
    ("tr", "tr:intl"),
    ("jp", "jp:oadg109a jp:kana86"),
    (
        "us:dvorak",
        "cz:dvorak-ucw us:dvorak-alt-intl us:dvorak-mac ee:dvorak ph:dvorak is:dvorak \
         pl:dvorak pl:dvorak_quotes pl:dvorak_altquotes",
    ),
    ("us:colemak", "ph:colemak"),
    ("us:workman", "us:workman-intl"),
    (
        "ru",
        "by:ru kz:ruskaz ru:cv ru:kom ru:chm ru:srp ru:sah tj:legacy",
    ),
    ("ua", "ua:winkeys"),
    (
        "rs",
        "me:cyrillic me:cyrillicalternatequotes rs:alternatequotes",
    ),
    ("mk", "mk:nodeadkeys"),
    ("gr", "gr:simple"),
    ("ara", "eg iq sy"),
    ("ir", "af af:fa-olpc ir:pes_keypad"),
    ("rs:latinyz", "ba:us me:latinyz"),
    ("fr:bepo", "fr:bepo_latin9"),
    ("us:dvp", "pl:dvp"),
    ("nl", "nl:std"),
    ("fr:latin9", "fr:latin9_nodeadkeys"),
    ("pt:mac", "pt:mac_nodeadkeys"),
    ("no:mac", "no:mac_nodeadkeys"),
    (
        "hu:qwerty",
        "hu:101_qwerty_comma_dead hu:101_qwerty_comma_nodead hu:101_qwerty_dot_dead \
         hu:101_qwerty_dot_nodead",
    ),
    ("us:colemak_dh_iso", "gb:colemak_dh no:colemak_dh"),
];

/// Every known legend, the US one first.
const LEGENDS: &[Legend] = &[
    Legend {
        name: "US",
        // The other countries whose layout types what is on a US keyboard
        xkb: &[
            "us", "au", "bw", "cm", "cn", "eu", "gh", "id", "ke", "kr", "ng", "nz", "ph", "pl",
            "tw", "za",
        ],
        printed: true,
        plain: "`1234567890-=qwertyuiop[]asdfghjkl;'\\zxcvbnm,./<  ",
        shifted: "~!@#$%^&*()_+QWERTYUIOP{}ASDFGHJKL:\"|ZXCVBNM<>?>  ",
    },
    Legend {
        name: "British",
        xkb: &["gb", "uk", "ie"],
        printed: true,
        plain: "`1234567890-=qwertyuiop[]asdfghjkl;'#zxcvbnm,./\\  ",
        shifted: "¬!\"£$%^&*()_+QWERTYUIOP{}ASDFGHJKL:@~ZXCVBNM<>?|  ",
    },
    Legend {
        name: "German",
        xkb: &["de", "at"],
        printed: true,
        plain: "^1234567890ß´qwertzuiopü+asdfghjklöä#yxcvbnm,.-<  ",
        shifted: "°!\"§$%&/()=?`QWERTZUIOPÜ*ASDFGHJKLÖÄ'YXCVBNM;:_>  ",
    },
    Legend {
        name: "Swiss German",
        xkb: &["ch"],
        printed: true,
        plain: "§1234567890'^qwertzuiopü¨asdfghjklöä$yxcvbnm,.-<  ",
        shifted: "°+\"*ç%&/()=?`QWERTZUIOPè!ASDFGHJKLéà£YXCVBNM;:_>  ",
    },
    Legend {
        name: "Swiss French",
        xkb: &["ch:fr"],
        printed: true,
        plain: "§1234567890'^qwertzuiopè¨asdfghjkléà$yxcvbnm,.-<  ",
        shifted: "°+\"*ç%&/()=?`QWERTZUIOPü!ASDFGHJKLöä£YXCVBNM;:_>  ",
    },
    Legend {
        name: "French",
        xkb: &["fr"],
        printed: true,
        plain: "²&é\"'(-è_çà)=azertyuiop^$qsdfghjklmù*wxcvbn,;:!<  ",
        shifted: "~1234567890°+AZERTYUIOP¨£QSDFGHJKLM%µWXCVBN?./§>  ",
    },
    Legend {
        name: "Belgian",
        xkb: &["be"],
        printed: true,
        plain: "²&é\"'(§è!çà)-azertyuiop^$qsdfghjklmùµwxcvbn,;:=<  ",
        shifted: "³1234567890°_AZERTYUIOP¨*QSDFGHJKLM%£WXCVBN?./+>  ",
    },
    Legend {
        name: "Spanish",
        xkb: &["es"],
        printed: true,
        plain: "º1234567890'¡qwertyuiop`+asdfghjklñ´çzxcvbnm,.-<  ",
        shifted: "ª!\"·$%&/()=?¿QWERTYUIOP^*ASDFGHJKLÑ¨ÇZXCVBNM;:_>  ",
    },
    Legend {
        name: "Latin American",
        xkb: &["latam"],
        printed: true,
        plain: "|1234567890'¿qwertyuiop´+asdfghjklñ{}zxcvbnm,.-<  ",
        shifted: "°!\"#$%&/()=?¡QWERTYUIOP¨*ASDFGHJKLÑ[]ZXCVBNM;:_>  ",
    },
    Legend {
        name: "Italian",
        xkb: &["it"],
        printed: true,
        plain: "\\1234567890'ìqwertyuiopè+asdfghjklòàùzxcvbnm,.-<  ",
        shifted: "|!\"£$%&/()=?^QWERTYUIOPé*ASDFGHJKLç°§ZXCVBNM;:_>  ",
    },
    Legend {
        name: "Portuguese",
        xkb: &["pt"],
        printed: true,
        plain: "\\1234567890'«qwertyuiop+´asdfghjklçº~zxcvbnm,.-<  ",
        shifted: "|!\"#$%&/()=?»QWERTYUIOP*`ASDFGHJKLÇª^ZXCVBNM;:_>  ",
    },
    Legend {
        name: "Brazilian",
        xkb: &["br"],
        printed: true,
        plain: "'1234567890-=qwertyuiop´[asdfghjklç~]zxcvbnm,.;\\/ ",
        shifted: "\"!@#$%¨&*()_+QWERTYUIOP`{ASDFGHJKLÇ^}ZXCVBNM<>:|? ",
    },
    Legend {
        name: "Danish",
        xkb: &["dk"],
        printed: true,
        plain: "½1234567890+´qwertyuiopå¨asdfghjklæø'zxcvbnm,.-<  ",
        shifted: "§!\"#¤%&/()=?`QWERTYUIOPÅ^ASDFGHJKLÆØ*ZXCVBNM;:_>  ",
    },
    Legend {
        name: "Norwegian",
        xkb: &["no"],
        printed: true,
        plain: "|1234567890+\\qwertyuiopå¨asdfghjkløæ'zxcvbnm,.-<  ",
        shifted: "§!\"#¤%&/()=?`QWERTYUIOPÅ^ASDFGHJKLØÆ*ZXCVBNM;:_>  ",
    },
    Legend {
        name: "Swedish/Finnish",
        xkb: &["se", "fi"],
        printed: true,
        plain: "§1234567890+´qwertyuiopå¨asdfghjklöä'zxcvbnm,.-<  ",
        shifted: "½!\"#¤%&/()=?`QWERTYUIOPÅ^ASDFGHJKLÖÄ*ZXCVBNM;:_>  ",
    },
    Legend {
        name: "Icelandic",
        xkb: &["is"],
        printed: true,
        plain: "°1234567890ö-qwertyuiopð'asdfghjklæ´+zxcvbnm,.þ<  ",
        shifted: "¨!\"#$%&/()=Ö_QWERTYUIOPÐ?ASDFGHJKLÆ´*ZXCVBNM;:Þ>  ",
    },
    Legend {
        name: "Estonian",
        xkb: &["ee"],
        printed: true,
        plain: "ˇ1234567890+´qwertyuiopüõasdfghjklöä'zxcvbnm,.-<  ",
        shifted: "~!\"#¤%&/()=?`QWERTYUIOPÜÕASDFGHJKLÖÄ*ZXCVBNM;:_>  ",
    },
    Legend {
        name: "Latvian",
        xkb: &["lv"],
        printed: true,
        plain: "`1234567890-=qwertyuiop[]asdfghjkl;'\\zxcvbnm,./<  ",
        shifted: "~!@#$%^&*()_+QWERTYUIOP{}ASDFGHJKL:\"|ZXCVBNM<>?>  ",
    },
    Legend {
        name: "Lithuanian",
        xkb: &["lt"],
        printed: true,
        plain: "`ąčęėįšųū„“-žqwertyuiop[]asdfghjkl;'\\zxcvbnm,./–  ",
        shifted: "~ĄČĘĖĮŠŲŪ()_ŽQWERTYUIOP{}ASDFGHJKL:\"|ZXCVBNM<>?€  ",
    },
    Legend {
        name: "Czech",
        xkb: &["cz"],
        printed: true,
        plain: ";+ěščřžýáíé=´qwertzuiopú)asdfghjklů§¨yxcvbnm,.-\\  ",
        shifted: "°1234567890%ˇQWERTZUIOP/(ASDFGHJKL\"!'YXCVBNM?:_|  ",
    },
    Legend {
        name: "Czech (QWERTY)",
        xkb: &["cz:qwerty"],
        printed: true,
        plain: ";+ěščřžýáíé=´qwertyuiopú)asdfghjklů§¨zxcvbnm,.-\\  ",
        shifted: "°1234567890%ˇQWERTYUIOP/(ASDFGHJKL\"!'ZXCVBNM?:_|  ",
    },
    Legend {
        name: "Slovak",
        xkb: &["sk"],
        printed: true,
        plain: ";+ľščťžýáíé=´qwertzuiopúäasdfghjklô§ňyxcvbnm,.-\\  ",
        shifted: "°1234567890%ˇQWERTZUIOP/(ASDFGHJKL\"!)YXCVBNM?:_|  ",
    },
    Legend {
        name: "Slovak (QWERTY)",
        xkb: &["sk:qwerty"],
        printed: true,
        plain: ";+ľščťžýáíé=´qwertyuiopúäasdfghjklô§ňzxcvbnm,.-\\  ",
        shifted: "°1234567890%ˇQWERTYUIOP/(ASDFGHJKL\"!)ZXCVBNM?:_|  ",
    },
    Legend {
        name: "Hungarian",
        xkb: &["hu"],
        printed: true,
        plain: "0123456789öüóqwertzuiopőúasdfghjkléáűyxcvbnm,.-í  ",
        shifted: "§'\"+!%/=()ÖÜÓQWERTZUIOPŐÚASDFGHJKLÉÁŰYXCVBNM?:_Í  ",
    },
    Legend {
        name: "Slovenian/Croatian",
        xkb: &["si"],
        printed: true,
        plain: "¸1234567890'+qwertzuiopšđasdfghjklčćžyxcvbnm,.-<  ",
        shifted: "¨!\"#$%&/()=?*QWERTZUIOPŠĐASDFGHJKLČĆŽYXCVBNM;:_>  ",
    },
    Legend {
        name: "Croatian/Serbian (Latin)",
        xkb: &["rs:latin", "hr", "me", "ba"],
        printed: true,
        plain: "`1234567890'+qwertzuiopšđasdfghjklčćžyxcvbnm,.-<  ",
        shifted: "~!\"#$%&/()=?*QWERTZUIOPŠĐASDFGHJKLČĆŽYXCVBNM;:_>  ",
    },
    Legend {
        name: "Romanian",
        xkb: &["ro"],
        printed: true,
        plain: "`1234567890-=qwertyuiop[]asdfghjkl;'\\zxcvbnm,./\\  ",
        shifted: "~!@#$%^&*()_+QWERTYUIOP{}ASDFGHJKL:\"|ZXCVBNM<>?|  ",
    },
    Legend {
        name: "Albanian",
        xkb: &["al"],
        printed: true,
        plain: "\\1234567890-=qwertzuiopç@asdfghjklë[]yxcvbnm,./<  ",
        shifted: "|!\"#$%^&*()_+QWERTZUIOPÇ'ASDFGHJKLË{}YXCVBNM;:?>  ",
    },
    Legend {
        name: "Turkish",
        xkb: &["tr"],
        printed: true,
        plain: "\"1234567890*-qwertyuıopğüasdfghjklşi,zxcvbnmöç.<  ",
        shifted: "é!'^+%&/()=?_QWERTYUIOPĞÜASDFGHJKLŞİ;ZXCVBNMÖÇ:>  ",
    },
    Legend {
        name: "Turkish F",
        xkb: &["tr:f"],
        printed: true,
        plain: "+1234567890/-fgğıodrnhpqwuieaütkmlyşxjövcçzsb.,<  ",
        shifted: "*!\"^$%&'()=?_FGĞIODRNHPQWUİEAÜTKMLYŞXJÖVCÇZSB:;>  ",
    },
    Legend {
        name: "Canadian French",
        xkb: &["ca"],
        printed: true,
        plain: "#1234567890-=qwertyuiop^¸asdfghjkl;`<zxcvbnm,.é«  ",
        shifted: "|!\"/$%?&*()_+QWERTYUIOP^¨ASDFGHJKL:`>ZXCVBNM'.É»  ",
    },
    Legend {
        name: "Canadian (CSA)",
        xkb: &["ca:multix"],
        printed: true,
        plain: "/1234567890-=qwertyuiop^çasdfghjkl;èàzxcvbnm,.éù  ",
        shifted: "\\!@#$%?&*()_+QWERTYUIOP¨ÇASDFGHJKL:ÈÀZXCVBNM'\"ÉÙ  ",
    },
    Legend {
        name: "Japanese",
        xkb: &["jp"],
        printed: true,
        plain: "半1234567890-^qwertyuiop@[asdfghjkl;:]zxcvbnm,./<\\¥",
        shifted: " !\"#$%&'()~=~QWERTYUIOP`{ASDFGHJKL+*}ZXCVBNM<>?>_|",
    },
    Legend {
        name: "Dvorak",
        xkb: &["us:dvorak"],
        printed: false,
        plain: "`1234567890[]',.pyfgcrl/=aoeuidhtns-\\;qjkxbmwvz<  ",
        shifted: "~!@#$%^&*(){}\"<>PYFGCRL?+AOEUIDHTNS_|:QJKXBMWVZ>  ",
    },
    Legend {
        name: "Colemak",
        xkb: &["us:colemak"],
        printed: false,
        plain: "`1234567890-=qwfpgjluy;[]arstdhneio'\\zxcvbkm,./-  ",
        shifted: "~!@#$%^&*()_+QWFPGJLUY:{}ARSTDHNEIO\"|ZXCVBKM<>?_  ",
    },
    Legend {
        name: "Colemak-DH",
        xkb: &["us:colemak_dh"],
        printed: false,
        plain: "`1234567890-=qwfpbjluy;[]arstgmneio'\\xcdvzkh,./z  ",
        shifted: "~!@#$%^&*()_+QWFPBJLUY:{}ARSTGMNEIO\"|XCDVZKH<>?Z  ",
    },
    Legend {
        name: "Workman",
        xkb: &["us:workman"],
        printed: false,
        plain: "`1234567890-=qdrwbjfup;[]ashtgyneoi'\\zxmcvkl,./<  ",
        shifted: "~!@#$%^&*()_+QDRWBJFUP:{}ASHTGYNEOI\"|ZXMCVKL<>?>  ",
    },
    Legend {
        name: "Russian",
        xkb: &["ru"],
        printed: false,
        plain: "ё1234567890-=йцукенгшщзхъфывапролджэ\\ячсмитьбю./  ",
        shifted: "Ё!\"№;%:?*()_+ЙЦУКЕНГШЩЗХЪФЫВАПРОЛДЖЭ/ЯЧСМИТЬБЮ,|  ",
    },
    Legend {
        name: "Ukrainian",
        xkb: &["ua"],
        printed: false,
        plain: "'1234567890-=йцукенгшщзхїфівапролджєґячсмитьбю./  ",
        shifted: "ʼ!\"№;%:?*()_+ЙЦУКЕНГШЩЗХЇФІВАПРОЛДЖЄҐЯЧСМИТЬБЮ,|  ",
    },
    Legend {
        name: "Belarusian",
        xkb: &["by"],
        printed: false,
        plain: "ё1234567890-=йцукенгшўзх'фывапролджэ\\ячсмітьбю./  ",
        shifted: "Ё!\"№;%:?*()_+ЙЦУКЕНГШЎЗХ'ФЫВАПРОЛДЖЭ/ЯЧСМІТЬБЮ,|  ",
    },
    Legend {
        name: "Bulgarian",
        xkb: &["bg"],
        printed: false,
        plain: "(1234567890-.,уеишщксдзц;ьяаожгтнвмч„юйъэфхпрлбѝ  ",
        shifted: ")!?+\"%=:/–№$€ыУЕИШЩКСДЗЦ§ѝЯАОЖГТНВМЧ“ЮЙЪЭФХПРЛБЍ  ",
    },
    Legend {
        name: "Serbian",
        xkb: &["rs"],
        printed: false,
        plain: "`1234567890'+љњертзуиопшђасдфгхјклчћжжџцвбнм,.-<  ",
        shifted: "~!\"#$%&/()=?*ЉЊЕРТЗУИОПШЂАСДФГХЈКЛЧЋЖЖЏЦВБНМ;:_>  ",
    },
    Legend {
        name: "Macedonian",
        xkb: &["mk"],
        printed: false,
        plain: "`1234567890-=љњертѕуиопшѓасдфгхјклчќжзџцвбнм,./<  ",
        shifted: "~!„“$%^&*()_+ЉЊЕРТЅУИОПШЃАСДФГХЈКЛЧЌЖЗЏЦВБНМ;:?>  ",
    },
    Legend {
        name: "Greek",
        xkb: &["gr"],
        printed: false,
        plain: "`1234567890-=;ςερτυθιοπ[]ασδφγηξκλ´'\\ζχψωβνμ,./«  ",
        shifted: "~!@#$%^&*()_+:ΣΕΡΤΥΘΙΟΠ{}ΑΣΔΦΓΗΞΚΛ¨\"|ΖΧΨΩΒΝΜ<>?»  ",
    },
    Legend {
        name: "Hebrew",
        xkb: &["il"],
        printed: false,
        plain: ";1234567890-=/'קראטוןםפ][שדגכעיחלךף,\\זסבהנמצתץ.<  ",
        shifted: "~!@#$%^&*)(_+QWERTYUIOP}{ASDFGHJKL:\"|ZXCVBNM><?>  ",
    },
    Legend {
        name: "Kazakh",
        xkb: &["kz"],
        printed: false,
        plain: "(\"әіңғ,.үұқөһйцукенгшщзхъфывапролджэ\\ячсмитьбю№<  ",
        shifted: ")!ӘІҢҒ;:ҮҰҚӨҺЙЦУКЕНГШЩЗХЪФЫВАПРОЛДЖЭ/ЯЧСМИТЬБЮ?>  ",
    },
    Legend {
        name: "Georgian",
        xkb: &["ge"],
        printed: false,
        plain: "„1234567890-=ქწერტყუიოპ[]ასდფგჰჯკლ;'\\ზხცვბნმ,./«  ",
        shifted: "“!@#$%^&*()_+QჭEღთYUIOP{}AშDFGHჟKL:\"|ძXჩVBNM<>?»  ",
    },
    Legend {
        name: "Armenian",
        xkb: &["am"],
        printed: false,
        plain: "՝ֆձ֊,։՞․՛)օէղճփբսմուկըթծցջվգեանիտհպր»ժդչյզլքխշռ?  ",
        shifted: "՜ՖՁ—$…%և՚(ՕԷՂՃՓԲՍՄՈՒԿԸԹԾՑՋՎԳԵԱՆԻՏՀՊՐ«ԺԴՉՅԶԼՔԽՇՌ֊  ",
    },
    Legend {
        name: "Arabic",
        xkb: &["ara"],
        printed: false,
        plain: "ذ1234567890-=ضصثقفغعهخحجدشسيبلاتنمكط\\ئءؤرﻻىةوزظ|  ",
        shifted: "\u{651}!@#$%^&*)(_+\u{64e}\u{64b}\u{64f}\u{64c}ﻹإ`÷×؛<>\u{650}\u{64d}][ﻷأـ،/:\"|~\u{652}}{ﻵآ',.؟…  ",
    },
    Legend {
        name: "Persian",
        xkb: &["ir"],
        printed: false,
        plain: "\u{200d}۱۲۳۴۵۶۷۸۹۰-=ضصثقفغعهخحجچشسیبلاتنمکگ\\ظطزرذدپو./<  ",
        shifted: "÷!٬٫﷼٪×،*)(ـ+\u{652}\u{64c}\u{64d}\u{64b}\u{64f}\u{650}\u{64e}\u{651}][}{ؤئيإأآة»«:؛|ك\u{653}ژ\u{670}\u{200c}\u{654}ء><؟>  ",
    },
    Legend {
        name: "Thai",
        xkb: &["th"],
        printed: false,
        plain: "_ๅ/-ภถ\u{e38}\u{e36}คตจขชๆไำพะ\u{e31}\u{e35}รนยบลฟหกดเ\u{e49}\u{e48}าสวงฃผปแอ\u{e34}\u{e37}ทมใฝ<  ",
        shifted: "%+๑๒๓๔\u{e39}฿๕๖๗๘๙๐\"ฎฑธ\u{e4d}\u{e4a}ณฯญฐ,ฤฆฏโฌ\u{e47}\u{e4b}ษศซ.ฅ()ฉฮ\u{e3a}\u{e4c}?ฒฬฦ>  ",
    },
    Legend {
        name: "Czech (QWERTY, extra backslash)",
        xkb: &["cz:qwerty_bksl"],
        printed: false,
        plain: ";+ěščřžýáíé=´qwertyuiopú)asdfghjklů§\\zxcvbnm,.-\\  ",
        shifted: "°1234567890%ˇQWERTYUIOP/(ASDFGHJKL\"!|ZXCVBNM?:_|  ",
    },
    Legend {
        name: "Slovak (QWERTY, extra backslash)",
        xkb: &["sk:qwerty_bksl"],
        printed: false,
        plain: ";+ľščťžýáíé=´qwertyuiopúäasdfghjklô§\\zxcvbnm,.-\\  ",
        shifted: "°1234567890%ˇQWERTYUIOP/(ASDFGHJKL\"!|ZXCVBNM?:_(  ",
    },
    Legend {
        name: "Serbian (Latin, QWERTY)",
        xkb: &["rs:latinyz"],
        printed: false,
        plain: "`1234567890'+qwertyuiopšđasdfghjklčćžzxcvbnm,.-<  ",
        shifted: "~!\"#$%&/()=?*QWERTYUIOPŠĐASDFGHJKLČĆŽZXCVBNM;:_>  ",
    },
    Legend {
        name: "German (Neo 2)",
        xkb: &["de:neo"],
        printed: false,
        plain: "^1234567890-`xvlcwkhgfqß´uiaeosnrtdy üöäpzbm,.j   ",
        shifted: "ˇ°§ℓ»«$€„“”—¸XVLCWKHGFQẞ~UIAEOSNRTDY ÜÖÄPZBM–•J   ",
    },
    Legend {
        name: "French (BÉPO)",
        xkb: &["fr:bepo"],
        printed: false,
        plain: "$\"«»()@+-/*=%bépoè^vdljzwauie,ctsrnmçàyx.k'qghfê  ",
        shifted: "#1234567890°`BÉPOÈ!VDLJZWAUIE;CTSRNMÇÀYX:K?QGHFÊ  ",
    },
    Legend {
        name: "Dvorak (international)",
        xkb: &["us:dvorak-intl"],
        printed: false,
        plain: "`1234567890[]´,.pyfgcrl/=aoeuidhtns-\\;qjkxbmwvz\\  ",
        shifted: "~!@#$%^&*(){}¨<>PYFGCRL?+AOEUIDHTNS_|:QJKXBMWVZ|  ",
    },
    Legend {
        name: "Programmer Dvorak",
        xkb: &["us:dvp"],
        printed: false,
        plain: "$&[{}(=*)+]!#;,.pyfgcrl/@aoeuidhtns-\\'qjkxbmwvz<  ",
        shifted: "~%7531902468`:<>PYFGCRL?^AOEUIDHTNS_|\"QJKXBMWVZ>  ",
    },
    Legend {
        name: "Colemak-DH (ISO)",
        xkb: &["us:colemak_dh_iso"],
        printed: false,
        plain: "`1234567890-=qwfpbjluy;[]arstgmneio'#xcdv\\kh,./z  ",
        shifted: "~!@#$%^&*()_+QWFPBJLUY:{}ARSTGMNEIO\"~XCDV|KH<>?Z  ",
    },
    Legend {
        name: "Russian (phonetic)",
        xkb: &["ru:phonetic"],
        printed: false,
        plain: "ю1234567890-чявертыуиопшщасдфгхйкл;'эзьцжбнм,./|  ",
        shifted: "Ю!@ёЁъЪ&*()_ЧЯВЕРТЫУИОПШЩАСДФГХЙКЛ:\"ЭЗЬЦЖБНМ<>?¦  ",
    },
    Legend {
        name: "Russian (phonetic, Windows)",
        xkb: &["ru:phonetic_winkeys"],
        printed: false,
        plain: "ю1234567890-ьявертыуиопшщасдфгчйкл;'эзхцжбнм,./|  ",
        shifted: "Ю!@ёЁъЪ&*()_ЬЯВЕРТЫУИОПШЩАСДФГЧЙКЛ:\"ЭЗХЦЖБНМ<>?¦  ",
    },
    Legend {
        name: "Ukrainian (phonetic)",
        xkb: &["ua:phonetic"],
        printed: false,
        plain: "'1234567890-=явертиуіопшщасдфгхйклґчюзьцжбнмїє//  ",
        shifted: "~!\"#*:,.;()_+ЯВЕРТИУІОПШЩАСДФГХЙКЛҐЧЮЗЬЦЖБНМЇЄ?|  ",
    },
    Legend {
        name: "Bulgarian (traditional phonetic)",
        xkb: &["bg:phonetic"],
        printed: false,
        plain: "ч1234567890-=явертъуиопшщасдфгхйкл;'юзьцжбнм,./ѝ  ",
        shifted: "Ч!@№$%€§*()–+ЯВЕРТЪУИОПШЩАСДФГХЙКЛ:\"ЮЗѝЦЖБНМ„“?Ѝ  ",
    },
    Legend {
        name: "Bulgarian (new phonetic)",
        xkb: &["bg:bas_phonetic"],
        printed: false,
        plain: "ю1234567890-=чшертъуиопящасдфгхйкл;'ьзжцвбнм,./ѝ  ",
        shifted: "Ю!@№$%€§*()–+ЧШЕРТЪУИОПЯЩАСДФГХЙКЛ:\"ѝЗЖЦВБНМ„“?Ѝ  ",
    },
    Legend {
        name: "Dutch",
        xkb: &["nl"],
        printed: false,
        plain: "@1234567890/°qwertyuiop¨*asdfghjkl+´<zxcvbnm,.-]  ",
        shifted: "§!\"#$%&_()'?~QWERTYUIOP^|ASDFGHJKL±`>ZXCVBNM;:=[  ",
    },
    Legend {
        name: "Faroese",
        xkb: &["fo"],
        printed: false,
        plain: "½1234567890+´qwertyuiopåðasdfghjklæø'zxcvbnm,.-<  ",
        shifted: "§!\"#¤%&/()=?`QWERTYUIOPÅÐASDFGHJKLÆØ*ZXCVBNM;:_>  ",
    },
    Legend {
        name: "Maltese",
        xkb: &["mt"],
        printed: false,
        plain: "ċ1234567890-=qwertyuiopġħasdfghjkl;'#zxcvbnm,./ż  ",
        shifted: "Ċ!\"€$%^&*()_+QWERTYUIOPĠĦASDFGHJKL:@~ZXCVBNM<>?Ż  ",
    },
    Legend {
        name: "British (Macintosh)",
        xkb: &["gb:mac"],
        printed: true,
        plain: "§1234567890-=qwertyuiop[]asdfghjkl;'\\zxcvbnm,./`  ",
        shifted: "±!@£$%^&*()_+QWERTYUIOP{}ASDFGHJKL:\"|ZXCVBNM<>?~  ",
    },
    Legend {
        name: "Dvorak (British)",
        xkb: &["gb:dvorak"],
        printed: false,
        plain: "`1234567890[]',.pyfgcrl/=aoeuidhtns-#;qjkxbmwvz\\  ",
        shifted: "¬!\"£$%^&*(){}@<>PYFGCRL?+AOEUIDHTNS_~:QJKXBMWVZ|  ",
    },
    Legend {
        name: "Dvorak (left hand)",
        xkb: &["us:dvorak-l"],
        printed: false,
        plain: "`[]/pfmlj4321;qbyurso.65=-kcdtheaz87\\'xgvwni,09<  ",
        shifted: "~{}?PFMLJ$#@!:QBYURSO>^%+_KCDTHEAZ*&|\"XGVWNI<)(>  ",
    },
    Legend {
        name: "Dvorak (right hand)",
        xkb: &["us:dvorak-r"],
        printed: false,
        plain: "`1234jlmfp/[]56q.orsuyb;=78zaehtdck-\\90x,inwvg'<  ",
        shifted: "~!@#$JLMFP?{}%^Q>ORSUYB:+&*ZAEHTDCK_|()X<INWVG\">  ",
    },
    Legend {
        name: "Dvorak (Spanish)",
        xkb: &["es:dvorak"],
        printed: false,
        plain: "º1234567890'¡.,ñpyfgchl`+aoeuidrtns´ç-qjkxbmwvz<  ",
        shifted: "ª!\"·$%&/()=?¿:;ÑPYFGCHL^*AOEUIDRTNS¨Ç_QJKXBMWVZ>  ",
    },
    Legend {
        name: "German (QWERTY)",
        xkb: &["de:qwerty"],
        printed: false,
        plain: "^1234567890ß´qwertyuiopü+asdfghjklöä#zxcvbnm,.-<  ",
        shifted: "°!\"§$%&/()=?`QWERTYUIOPÜ*ASDFGHJKLÖÄ'ZXCVBNM;:_>  ",
    },
    Legend {
        name: "French (legacy)",
        xkb: &["fr:latin9"],
        printed: false,
        plain: "œ&é\"'(-è_çà)=azertyuiop^$qsdfghjklmù*wxcvbn,;:!<  ",
        shifted: "Œ1234567890°+AZERTYUIOP¨£QSDFGHJKLM%µWXCVBN?./§>  ",
    },
    Legend {
        name: "French (AFNOR)",
        xkb: &["fr:afnor"],
        printed: false,
        plain: "@àéèê()‘’«»'^azertyuiop-+qsdfghjklm/*wxcvbn.,:;<  ",
        shifted: "#1234567890\"¨AZERTYUIOP–±QSDFGHJKLM\\½WXCVBN?!…=>  ",
    },
    Legend {
        name: "French (Macintosh)",
        xkb: &["fr:mac"],
        printed: true,
        plain: "@&é\"'(§è!çà)-azertyuiop^$qsdfghjklmù`wxcvbn,;:=<  ",
        shifted: "#1234567890°_AZERTYUIOP¨*QSDFGHJKLM%£WXCVBN?./+>  ",
    },
    Legend {
        name: "Portuguese (Macintosh)",
        xkb: &["pt:mac"],
        printed: true,
        plain: "`1234567890'+qwertyuiopº´asdfghjklç~\\zxcvbnm,.-<  ",
        shifted: "~!\"#$%&/()=?*QWERTYUIOPª`ASDFGHJKLÇ^|ZXCVBNM;:_>  ",
    },
    Legend {
        name: "Norwegian (Macintosh)",
        xkb: &["no:mac"],
        printed: true,
        plain: "|1234567890+`qwertyuiopå¨asdfghjkløæ@zxcvbnm,.-<  ",
        shifted: "§!\"#¤%&/()=?´QWERTYUIOPÅ^ASDFGHJKLØÆ*ZXCVBNM;:_>  ",
    },
    Legend {
        name: "Brazilian (no accent keys)",
        xkb: &["br:nodeadkeys"],
        printed: false,
        plain: "'1234567890-=qwertyuiop'[asdfghjklç~]zxcvbnm,.;\\/ ",
        shifted: "\"!@#$%¨&*()_+QWERTYUIOP`{ASDFGHJKLÇ^}ZXCVBNM<>:|? ",
    },
    Legend {
        name: "Latin American (no accent keys)",
        xkb: &["latam:nodeadkeys"],
        printed: false,
        plain: "|1234567890'¿qwertyuiop`+asdfghjklñ´çzxcvbnm,.-<  ",
        shifted: "°!\"#$%&/()=?¡QWERTYUIOP^*ASDFGHJKLÑ¨ÇZXCVBNM;:_>  ",
    },
    Legend {
        name: "Hungarian (QWERTY)",
        xkb: &["hu:qwerty"],
        printed: true,
        plain: "í123456789öüóqwertyuiopőúasdfghjkléáűzxcvbnm,.-<  ",
        shifted: "Í'\"+!%/=()ÖÜÓQWERTYUIOPŐÚASDFGHJKLÉÁŰZXCVBNM?:_>  ",
    },
    Legend {
        name: "Romanian (standard)",
        xkb: &["ro:std"],
        printed: true,
        plain: "„1234567890-=qwertyuiopăîasdfghjklșțâzxcvbnm,./\\  ",
        shifted: "”!@#$%^&*()_+QWERTYUIOPĂÎASDFGHJKLȘȚÂZXCVBNM;:?|  ",
    },
    Legend {
        name: "Romanian (QWERTZ)",
        xkb: &["ro:winkeys"],
        printed: false,
        plain: "]1234567890+'qwertzuiopăîasdfghjklșțâyxcvbnm,.-<  ",
        shifted: "[!\"#¤%&/()=?*QWERTZUIOPĂÎASDFGHJKLȘȚÂYXCVBNM;:_>  ",
    },
    Legend {
        name: "Lithuanian (IBM)",
        xkb: &["lt:ibm"],
        printed: false,
        plain: "`!\"/;:,.?()_+ąžertyuiopį„asdfghjklųė\\zūcvbnmčšę<  ",
        shifted: "~1234567890-=ĄŽERTYUIOPĮ“ASDFGHJKLŲĖ|ZŪCVBNMČŠĘ>  ",
    },
    Legend {
        name: "Polish (QWERTZ)",
        xkb: &["pl:qwertz"],
        printed: false,
        plain: "˙1234567890+'qwertzuiopżśasdfghjklłąóyxcvbnm,.-<  ",
        shifted: "˛!\"#$%&/()=?*QWERTZUIOPńćASDFGHJKLŁęźYXCVBNM;:_>  ",
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    fn de() -> &'static Legend {
        Legend::for_xkb("de").unwrap()
    }

    #[test]
    fn tables_cover_every_position() {
        for l in LEGENDS {
            assert_eq!(l.plain.chars().count(), POSITIONS.len(), "{}", l.name);
            assert_eq!(l.shifted.chars().count(), POSITIONS.len(), "{}", l.name);
        }
    }

    #[test]
    fn keys_are_named_as_printed() {
        let names = |id: &str, keys: &[u16]| -> Vec<String> {
            let l = Legend::for_xkb(id).unwrap();
            keys.iter()
                .map(|k| l.key_name(KeyCode(*k)).into_owned())
                .collect()
        };
        assert_eq!(names("de", &[44, 21, 39, 12]), ["Y", "Z", "Ö", "ß"]);
        // AZERTY: A/Q and Z/W swapped, M next to L, digits on Shift
        assert_eq!(
            names("fr", &[16, 30, 17, 44, 39, 50, 2]),
            ["A", "Q", "Z", "W", "M", "Comma", "1"]
        );
        assert_eq!(names("gb", &[43, 86, 30]), ["#", "Backslash", "A"]);
        assert_eq!(names("br", &[89, 53, 39]), ["Slash", "Semicolon", "Ç"]);
        assert_eq!(
            names("jp", &[43, 27, 124]),
            ["RightBracket", "LeftBracket", "¥"]
        );
        assert_eq!(names("tr", &[23, 40]), ["I", "İ"]);
        // Keys that type nothing keep their name
        assert_eq!(names("de", &[28, 97]), ["Enter", "RightCtrl"]);
    }

    #[test]
    fn layouts_used_on_us_keyboards_keep_the_us_names() {
        for id in ["us", "us:dvorak", "ru", "gr"] {
            let l = Legend::for_xkb(id).unwrap();
            assert_eq!(l.key_name(KeyCode(31)), "S", "{id}");
            assert_eq!(l.key_label(KeyCode(31)), None, "{id}");
        }
    }

    #[test]
    fn characters_are_traced_to_the_key_that_types_them() {
        let k = |l: &Legend, c, shift| l.key_for_char(c, shift).map(|k| k.0);
        assert_eq!(k(de(), 'z', None), Some(21));
        assert_eq!(k(de(), 'Z', None), Some(21));
        assert_eq!(k(de(), '#', None), Some(43));
        assert_eq!(k(de(), 'ü', None), Some(26));
        assert_eq!(k(de(), '<', None), Some(86));
        assert_eq!(k(de(), '/', None), Some(8));
        // AltGr+Q
        assert_eq!(k(de(), '@', None), None);
        let ru = Legend::for_xkb("ru").unwrap();
        assert_eq!(k(ru, 'ф', None), Some(30));
        assert_eq!(k(ru, 'Ф', None), Some(30));
        // On a US layout '<' is Shift+Comma, or the extra key of an ISO board
        assert_eq!(k(Legend::us(), '<', None), Some(51));
        assert_eq!(k(Legend::us(), '<', Some(false)), Some(86));
        assert_eq!(k(Legend::us(), 'é', None), None);
    }

    #[test]
    fn xkb_names_find_their_legend() {
        let name = |id: &str| Legend::for_xkb(id).map(|l| l.name);
        assert_eq!(name("at"), Some("German"));
        assert_eq!(name("fi"), Some("Swedish/Finnish"));
        assert_eq!(name("ch:fr"), Some("Swiss French"));
        assert_eq!(name("de:nodeadkeys"), Some("German"));
        assert_eq!(name("us:intl"), Some("US"));
        assert_eq!(name("pl"), Some("US"));
        assert_eq!(name("kr"), Some("US"));
        assert_eq!(name("xx"), None);
        for l in LEGENDS {
            // No two legends answer to the same name
            for id in l.xkb {
                assert_eq!(name(id), Some(l.name), "{id}");
            }
        }
    }

    #[test]
    fn key_names_follow_the_active_legend() {
        assert_eq!(keymap::key_name(KeyCode(44)), "Z");
        de().activate();
        assert_eq!(keymap::key_name(KeyCode(44)), "Y");
        Legend::us().activate();
        assert_eq!(keymap::key_name(KeyCode(44)), "Z");
    }

    #[test]
    fn a_variant_counts_as_its_layout_only_if_it_types_the_same() {
        let id = |id: &str| Legend::for_xkb(id).map(|l| l.id());
        for (variant, legend) in [
            ("de:T3", "de"),
            ("ch:fr_nodeadkeys", "ch:fr"),
            ("cz:winkeys-qwerty", "cz:qwerty"),
            ("us:altgr-intl", "us"),
            ("bg:phonetic", "bg:phonetic"),
            ("pl:dvp", "us:dvp"),
        ] {
            assert_eq!(id(variant), Some(legend), "{variant}");
        }
        // Letters elsewhere, or accent keys where the layout has none
        for variant in [
            "fr:ergol",
            "bg:bekl",
            "gr:polytonic",
            "fr:dvorak",
            "vn",
            "us:xx",
        ] {
            assert_eq!(id(variant), None, "{variant}");
        }
        let mut names: Vec<&str> = LEGENDS.iter().flat_map(|l| l.xkb).copied().collect();
        for (own, ids) in SAME_AS {
            assert_eq!(id(own), Some(*own), "{own}");
            names.extend(ids.split(' '));
        }
        let all = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), all, "an xkb name is listed twice");
        assert!(names.iter().all(|n| *n == n.to_lowercase()));
        for (id, on) in USED_ON {
            assert!(!Legend::for_xkb(id).unwrap().is_printed());
            assert!(Legend::for_xkb(on).unwrap().is_printed());
        }
    }

    #[test]
    fn the_script_of_a_layout_without_a_table_is_known() {
        for id in ["bg:bekl", "gr:polytonic", "kh", "ir:ku_ara", "af:ps"] {
            assert!(Legend::other_script(id), "{id}");
        }
        for id in [
            "fr:ergol",
            "vn",
            "rs:latinunicode",
            "ua:crh",
            "kz:latin",
            "xx",
            "",
        ] {
            assert!(!Legend::other_script(id), "{id}");
        }
    }

    #[test]
    fn a_letter_on_two_keys_is_on_the_one_whose_letter_it_is() {
        let key = |id: &str, c| {
            let legend = Legend::for_xkb(id).unwrap();
            [None, Some(false), Some(true)].map(|shift| legend.key_for_char(c, shift).unwrap().0)
        };
        // Sigma, and the final sigma left of it
        assert_eq!(key("gr", 'Σ'), [31; 3]);
        assert_eq!(key("gr", 'σ'), [31; 3]);
        assert_eq!(key("gr", 'ς'), [17; 3]);
        // The capital of the dotless i is not that of the dotted one
        assert_eq!(key("tr", 'I')[2], 23);
        assert_eq!(key("tr", 'İ'), [40; 3]);
        // On no other layout do two keys share just the capital
        for l in Legend::known() {
            let shared = Legend::typing_keys().any(|key| {
                let (plain, capital) = l.chars(key).unwrap();
                capital.is_uppercase()
                    && Legend::typing_keys()
                        .filter_map(|other| l.chars(other))
                        .any(|(p, c)| c == capital && p != plain)
            });
            assert_eq!(shared, l.id() == "gr", "{}", l.name);
        }
    }

    #[test]
    fn keys_are_named_by_what_is_printed_on_them() {
        let name = |id: &str, key| Legend::for_xkb(id).unwrap().key_name(KeyCode(key));
        // Nobody sells keyboards for these: they are typed on others
        assert_eq!(name("bg:phonetic", 16), "Q");
        assert_eq!(name("us:dvp", 16), "Q");
        assert_eq!(name("de:neo", 44), "Y");
        assert_eq!(name("fr:bepo", 16), "A");
        assert_eq!(name("cz:qwerty_bksl", 21), "Y");
        assert_eq!(name("cz:qwerty_bksl", 3), name("cz:qwerty", 3));
    }
    #[test]
    fn common_layouts_that_differ_from_their_base_have_a_table() {
        let id = |id: &str| Legend::for_xkb(id).map(|l| l.id());
        for own in [
            "nl",
            "mt",
            "gb:mac",
            "de:qwerty",
            "fr:latin9",
            "fr:afnor",
            "fr:mac",
            "br:nodeadkeys",
            "latam:nodeadkeys",
            "hu:qwerty",
            "ro:std",
            "ro:winkeys",
            "us:dvorak-l",
            "us:dvorak-r",
        ] {
            assert_eq!(id(own), Some(own));
        }
        let key = |id: &str, c| Legend::for_xkb(id).unwrap().key_for_char(c, None);
        // Croatian has a live backquote left of the 1, Slovenian an accent
        assert_eq!(key("hr", '`'), Some(KeyCode(41)));
        assert_eq!(key("si", '`'), None);
        assert_eq!(key("hr", 'ž'), Some(KeyCode(43)));
        assert_eq!(key("ro:std", 'ș'), Some(KeyCode(39)));
        assert_eq!(key("hu:qwerty", 'y'), Some(KeyCode(21)));
        // What is on the keys of those that keyboards are sold with
        let name = |id: &str, key| Legend::for_xkb(id).unwrap().key_name(KeyCode(key));
        assert_eq!(name("gb:mac", 43), "Backslash");
        assert_eq!(name("fr:mac", 53), "Equals");
        assert_eq!(name("ro:std", 39), "Ș");
        assert_eq!(name("de:qwerty", 44), "Y");
        assert_eq!(name("nl", 26), "LeftBracket");
    }

    #[test]
    fn the_capital_of_the_micro_sign_is_on_its_key() {
        for shift in [None, Some(false), Some(true)] {
            let key = |id: &str, c| Legend::for_xkb(id).unwrap().key_for_char(c, shift);
            assert_eq!(key("be", '\u{39c}'), Some(KeyCode(43)));
            assert_eq!(key("gr", '\u{39c}'), Some(KeyCode(50)));
            assert_eq!(key("de", '\u{39c}'), None);
        }
    }
}
