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

    /// The legend of an xkb layout: `de`, or `cz:qwerty` for a variant. A
    /// variant without a table of its own counts as its layout.
    pub fn for_xkb(id: &str) -> Option<&'static Legend> {
        let find = |id: &str| LEGENDS.iter().find(|l| l.xkb.contains(&id));
        let id = id.trim().to_ascii_lowercase();
        find(&id).or_else(|| find(id.split(':').next()?))
    }

    /// The id to save in config.toml.
    pub fn id(&self) -> &'static str {
        self.xkb[0]
    }

    /// Whether the legend's own characters are what to look for on the
    /// keyboard.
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
        if !self.printed || std::ptr::eq(self, Self::us()) {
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
        // Caps Lock types the capital of any letter
        let mut lower = c.to_lowercase();
        let lower = lower.next().filter(|_| lower.next().is_none());
        let plain = find(self.plain, c).or_else(|| find(self.plain, lower?));
        let shifted = find(self.shifted, c);
        match (plain, shifted) {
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
        xkb: &["si", "hr"],
        printed: true,
        plain: "¸1234567890'+qwertzuiopšđasdfghjklčćžyxcvbnm,.-<  ",
        shifted: "¨!\"#$%&/()=?*QWERTZUIOPŠĐASDFGHJKLČĆŽYXCVBNM;:_>  ",
    },
    Legend {
        name: "Serbian (Latin)",
        xkb: &["rs:latin", "me", "ba"],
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
        name: "Japanese",
        xkb: &["jp"],
        printed: true,
        plain: "半1234567890-^qwertyuiop@[asdfghjkl;:]zxcvbnm,./<\\¥",
        shifted: " !\"#$%&'()~=~QWERTYUIOP`{ASDFGHJKL+*}ZXCVBNM<>?>_|",
    },
    Legend {
        name: "Dvorak",
        xkb: &["us:dvorak", "us:dvorak-intl"],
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
}
