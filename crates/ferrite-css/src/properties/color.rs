//! `<color>` (CSS Color 4, plus `color-mix()`, `light-dark()` and relative
//! color syntax from CSS Color 5).
//!
//! Every absolute color is converted to sRGB while parsing: colors in wider
//! spaces are brought into the sRGB gamut with the CSS gamut-mapping
//! algorithm (Color 4 §13.2, binary search on OKLCh chroma with a
//! deltaEOK just-noticeable difference of 0.02). `currentcolor`,
//! `light-dark()` and mixes involving them stay symbolic until
//! computed-value time.

use std::sync::LazyLock;

use ferrite_gfx::Color;
use ferrite_gfx::compat::{CompatArea, report};

use super::ParseCx;
use super::input::{Input, PResult, ParseError};
use super::numeric::{
    Channels, NoRelativeUnits, NumberOrPercent, Range, parse_hue,
    parse_number_or_percentage_channels,
};
use crate::syntax::{ComponentValue, Token};
use crate::values::ColorValue;

/// A specified color.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SpecColor {
    /// Absolute sRGB color written as a hex or functional color.
    Abs(Color),
    /// An absolute color written as a keyword (named color, `transparent`
    /// or system color). The color is what the keyword stands for; the
    /// keyword is kept so that the specified value reads back as written
    /// (Color 4 §15 "serializing <color> values").
    Keyword(Color, ColorKeyword),
    CurrentColor,
    /// `light-dark(light, dark)` (CSS Color 5 §2.3).
    LightDark(Box<SpecColor>, Box<SpecColor>),
    /// A `color-mix()` whose inputs are not all absolute.
    Mix(Box<ColorMix>),
}

// The keyword is stored in the padding of the largest variant: a specified
// color stays 24 bytes (it sits inside `Specified`, the cascade's value type).
const _: () = assert!(std::mem::size_of::<SpecColor>() <= 24);

/// A color keyword: an index into the named colors, the system colors, or
/// the `transparent` keyword. One byte, so that `SpecColor` does not grow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ColorKeyword(u8);

impl ColorKeyword {
    pub(crate) const TRANSPARENT: ColorKeyword = ColorKeyword(u8::MAX);

    /// The keyword in ASCII lowercase.
    pub(crate) fn name(self) -> &'static str {
        let i = usize::from(self.0);
        match NAMED_COLORS.get(i) {
            Some((n, _)) => n,
            None if self == Self::TRANSPARENT => "transparent",
            None => SYSTEM_COLORS
                .get(i - NAMED_COLORS.len())
                .map_or("", |(n, _)| n),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ColorMix {
    pub(crate) method: Interpolation,
    pub(crate) a: SpecColor,
    pub(crate) b: SpecColor,
    /// Normalized weight of `a` (0–1).
    pub(crate) weight_a: f32,
    pub(crate) alpha_mult: f32,
}

impl SpecColor {
    pub(crate) const TRANSPARENT: SpecColor =
        SpecColor::Keyword(Color::TRANSPARENT, ColorKeyword::TRANSPARENT);

    /// Computed value (CSS Color 4 §4.6): absolute colors stay, `currentcolor`
    /// stays symbolic, `light-dark()` picks a branch for the used color
    /// scheme, and mixes are resolved with `current` standing for
    /// `currentcolor`.
    pub(crate) fn compute(&self, dark: bool, current: Color) -> ColorValue {
        match self {
            SpecColor::Abs(c) | SpecColor::Keyword(c, _) => ColorValue::Rgba(*c),
            SpecColor::CurrentColor => ColorValue::CurrentColor,
            SpecColor::LightDark(l, d) => {
                if dark {
                    d.compute(dark, current)
                } else {
                    l.compute(dark, current)
                }
            }
            SpecColor::Mix(m) => {
                let a = m.a.compute(dark, current).resolve(current);
                let b = m.b.compute(dark, current).resolve(current);
                ColorValue::Rgba(mix(
                    m.method,
                    srgb_abs(a),
                    srgb_abs(b),
                    m.weight_a,
                    m.alpha_mult,
                ))
            }
        }
    }

    fn is_abs(&self) -> Option<Color> {
        match self {
            SpecColor::Abs(c) | SpecColor::Keyword(c, _) => Some(*c),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Color spaces and conversions (CSS Color 4 §10 and its sample code)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Space {
    Srgb,
    SrgbLinear,
    DisplayP3,
    A98Rgb,
    ProphotoRgb,
    Rec2020,
    XyzD50,
    XyzD65,
    Lab,
    Lch,
    Oklab,
    Oklch,
    Hsl,
    Hwb,
}

impl Space {
    /// The `<color-interpolation-method>` keyword of the space.
    pub(crate) fn css_name(self) -> &'static str {
        match self {
            Space::Srgb => "srgb",
            Space::SrgbLinear => "srgb-linear",
            Space::DisplayP3 => "display-p3",
            Space::A98Rgb => "a98-rgb",
            Space::ProphotoRgb => "prophoto-rgb",
            Space::Rec2020 => "rec2020",
            Space::XyzD50 => "xyz-d50",
            Space::XyzD65 => "xyz-d65",
            Space::Lab => "lab",
            Space::Lch => "lch",
            Space::Oklab => "oklab",
            Space::Oklch => "oklch",
            Space::Hsl => "hsl",
            Space::Hwb => "hwb",
        }
    }

    /// Whether the space is polar (takes a hue interpolation method).
    pub(crate) fn is_polar(self) -> bool {
        self.hue_index().is_some()
    }

    fn hue_index(self) -> Option<usize> {
        match self {
            Space::Hsl | Space::Hwb => Some(0),
            Space::Lch | Space::Oklch => Some(2),
            _ => None,
        }
    }
}

/// A color in some space. Missing (`none`) components are `NaN` until
/// conversion, where they become 0 (Color 4 §4.4).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct AbsColor {
    pub space: Space,
    pub c: [f32; 3],
    pub alpha: f32,
}

type M3 = [[f64; 3]; 3];

fn mul(m: &M3, v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn invert(m: &M3) -> M3 {
    let [[a, b, c], [d, e, f], [g, h, i]] = *m;
    let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    let k = if det == 0.0 { 0.0 } else { 1.0 / det };
    [
        [
            (e * i - f * h) * k,
            (c * h - b * i) * k,
            (b * f - c * e) * k,
        ],
        [
            (f * g - d * i) * k,
            (a * i - c * g) * k,
            (c * d - a * f) * k,
        ],
        [
            (d * h - e * g) * k,
            (b * g - a * h) * k,
            (a * e - b * d) * k,
        ],
    ]
}

const SRGB_TO_XYZ: M3 = [
    [506752.0 / 1228815.0, 87881.0 / 245763.0, 12673.0 / 70218.0],
    [87098.0 / 409605.0, 175762.0 / 245763.0, 12673.0 / 175545.0],
    [7918.0 / 409605.0, 87881.0 / 737289.0, 1001167.0 / 1053270.0],
];
const XYZ_TO_SRGB: M3 = [
    [12831.0 / 3959.0, -329.0 / 214.0, -1974.0 / 3959.0],
    [
        -851781.0 / 878810.0,
        1648619.0 / 878810.0,
        36519.0 / 878810.0,
    ],
    [705.0 / 12673.0, -2585.0 / 12673.0, 705.0 / 667.0],
];
const P3_TO_XYZ: M3 = [
    [
        608311.0 / 1250200.0,
        189793.0 / 714400.0,
        198249.0 / 1000160.0,
    ],
    [
        35783.0 / 156275.0,
        247089.0 / 357200.0,
        198249.0 / 2500400.0,
    ],
    [0.0, 32229.0 / 714400.0, 5220557.0 / 5000800.0],
];
const A98_TO_XYZ: M3 = [
    [
        573536.0 / 994567.0,
        263643.0 / 1420810.0,
        187206.0 / 994567.0,
    ],
    [
        591459.0 / 1989134.0,
        6239551.0 / 9945670.0,
        374412.0 / 4972835.0,
    ],
    [
        53769.0 / 1989134.0,
        351524.0 / 4972835.0,
        4929758.0 / 4972835.0,
    ],
];
/// ProPhoto RGB is relative to D50.
const PROPHOTO_TO_XYZ50: M3 = [
    [
        0.797_766_644_900_642_3,
        0.135_181_297_400_533_08,
        0.031_347_734_128_392_2,
    ],
    [
        0.288_074_828_819_401_3,
        0.711_835_234_241_873,
        0.000_089_936_938_725_64,
    ],
    [0.0, 0.0, 0.825_104_602_510_460_2],
];
const REC2020_TO_XYZ: M3 = [
    [
        63426534.0 / 99577255.0,
        20160776.0 / 139408157.0,
        47086771.0 / 278816314.0,
    ],
    [
        26158966.0 / 99577255.0,
        472592308.0 / 697040785.0,
        8267143.0 / 139408157.0,
    ],
    [0.0, 19567812.0 / 697040785.0, 295819943.0 / 278816314.0],
];
/// Bradford chromatic adaptation.
const D50_TO_D65: M3 = [
    [
        0.955_473_421_488_075,
        -0.023_098_454_948_764_71,
        0.063_259_243_200_570_72,
    ],
    [
        -0.028_369_709_333_863_7,
        1.009_995_398_081_304_1,
        0.021_041_441_191_917_323,
    ],
    [
        0.012_314_014_864_481_998,
        -0.020_507_649_298_898_964,
        1.330_365_926_242_124,
    ],
];
const D65_TO_D50: M3 = [
    [
        1.047_929_792_544_997,
        0.022_946_870_601_609_652,
        -0.050_192_266_289_205_24,
    ],
    [
        0.029_627_808_770_055_99,
        0.990_434_426_753_879_9,
        -0.017_073_799_063_418_826,
    ],
    [
        -0.009_243_040_646_204_504,
        0.015_055_191_490_298_152,
        0.751_874_281_428_137_1,
    ],
];
const XYZ_TO_LMS: M3 = [
    [
        0.819_022_437_996_703,
        0.361_906_260_052_890_4,
        -0.128_873_781_520_987_9,
    ],
    [
        0.032_983_653_932_388_5,
        0.929_286_861_586_343_4,
        0.036_144_666_350_642_4,
    ],
    [
        0.048_177_189_359_624_2,
        0.264_239_531_752_730_8,
        0.633_547_828_469_430_9,
    ],
];
const LMS_TO_XYZ: M3 = [
    [
        1.226_879_875_845_924_3,
        -0.557_814_994_460_217_1,
        0.281_391_045_665_964_7,
    ],
    [
        -0.040_575_745_214_800_8,
        1.112_286_803_280_317,
        -0.071_711_058_065_516_4,
    ],
    [
        -0.076_372_936_674_660_1,
        -0.421_493_332_402_243_2,
        1.586_924_019_836_781_6,
    ],
];
const LMS_TO_OKLAB: M3 = [
    [
        0.210_454_268_309_314,
        0.793_617_774_702_305_4,
        -0.004_072_043_011_619_3,
    ],
    [
        1.977_998_532_431_168_4,
        -2.428_592_242_048_58,
        0.450_593_709_617_411,
    ],
    [
        0.025_904_042_465_547_8,
        0.782_771_712_457_529_6,
        -0.808_675_766_046_151,
    ],
];
const OKLAB_TO_LMS: M3 = [
    [1.0, 0.396_337_777_376_174_9, 0.215_803_757_309_913_6],
    [1.0, -0.105_561_345_815_658_6, -0.063_854_172_825_813_3],
    [1.0, -0.089_484_177_529_811_9, -1.291_485_548_019_409_2],
];

static XYZ_TO_P3: LazyLock<M3> = LazyLock::new(|| invert(&P3_TO_XYZ));
static XYZ_TO_A98: LazyLock<M3> = LazyLock::new(|| invert(&A98_TO_XYZ));
static XYZ50_TO_PROPHOTO: LazyLock<M3> = LazyLock::new(|| invert(&PROPHOTO_TO_XYZ50));
static XYZ_TO_REC2020: LazyLock<M3> = LazyLock::new(|| invert(&REC2020_TO_XYZ));

/// D50 white point (Color 4 §10.4), as XYZ with Y = 1.
const D50_WHITE: [f64; 3] = [0.3457 / 0.3585, 1.0, (1.0 - 0.3457 - 0.3585) / 0.3585];

fn srgb_decode(v: f64) -> f64 {
    let a = v.abs();
    if a <= 0.04045 {
        v / 12.92
    } else {
        v.signum() * ((a + 0.055) / 1.055).powf(2.4)
    }
}

fn srgb_encode(v: f64) -> f64 {
    let a = v.abs();
    if a > 0.003_130_8 {
        v.signum() * (1.055 * a.powf(1.0 / 2.4) - 0.055)
    } else {
        12.92 * v
    }
}

fn a98_decode(v: f64) -> f64 {
    v.signum() * v.abs().powf(563.0 / 256.0)
}

fn a98_encode(v: f64) -> f64 {
    v.signum() * v.abs().powf(256.0 / 563.0)
}

fn prophoto_decode(v: f64) -> f64 {
    const ET2: f64 = 16.0 / 512.0;
    if v.abs() <= ET2 {
        v / 16.0
    } else {
        v.signum() * v.abs().powf(1.8)
    }
}

fn prophoto_encode(v: f64) -> f64 {
    const ET: f64 = 1.0 / 512.0;
    if v.abs() >= ET {
        v.signum() * v.abs().powf(1.0 / 1.8)
    } else {
        16.0 * v
    }
}

const REC_ALPHA: f64 = 1.099_296_826_809_44;
const REC_BETA: f64 = 0.018_053_968_510_807;

fn rec2020_decode(v: f64) -> f64 {
    let a = v.abs();
    if a < REC_BETA * 4.5 {
        v / 4.5
    } else {
        v.signum() * ((a + REC_ALPHA - 1.0) / REC_ALPHA).powf(1.0 / 0.45)
    }
}

fn rec2020_encode(v: f64) -> f64 {
    let a = v.abs();
    if a > REC_BETA {
        v.signum() * (REC_ALPHA * a.powf(0.45) - (REC_ALPHA - 1.0))
    } else {
        4.5 * v
    }
}

fn map3(v: [f64; 3], f: fn(f64) -> f64) -> [f64; 3] {
    [f(v[0]), f(v[1]), f(v[2])]
}

fn lab_to_xyz50(l: f64, a: f64, b: f64) -> [f64; 3] {
    const K: f64 = 24389.0 / 27.0;
    const E: f64 = 216.0 / 24389.0;
    let f1 = (l + 16.0) / 116.0;
    let f0 = a / 500.0 + f1;
    let f2 = f1 - b / 200.0;
    let x = if f0.powi(3) > E {
        f0.powi(3)
    } else {
        (116.0 * f0 - 16.0) / K
    };
    let y = if l > K * E { f1.powi(3) } else { l / K };
    let z = if f2.powi(3) > E {
        f2.powi(3)
    } else {
        (116.0 * f2 - 16.0) / K
    };
    [x * D50_WHITE[0], y * D50_WHITE[1], z * D50_WHITE[2]]
}

fn xyz50_to_lab(xyz: [f64; 3]) -> [f64; 3] {
    const K: f64 = 24389.0 / 27.0;
    const E: f64 = 216.0 / 24389.0;
    let f = |v: f64| {
        if v > E {
            v.cbrt()
        } else {
            (K * v + 16.0) / 116.0
        }
    };
    let x = f(xyz[0] / D50_WHITE[0]);
    let y = f(xyz[1] / D50_WHITE[1]);
    let z = f(xyz[2] / D50_WHITE[2]);
    [116.0 * y - 16.0, 500.0 * (x - y), 200.0 * (y - z)]
}

fn oklab_to_xyz(l: f64, a: f64, b: f64) -> [f64; 3] {
    let lms = mul(&OKLAB_TO_LMS, [l, a, b]);
    mul(&LMS_TO_XYZ, map3(lms, |v| v * v * v))
}

fn xyz_to_oklab(xyz: [f64; 3]) -> [f64; 3] {
    let lms = mul(&XYZ_TO_LMS, xyz);
    mul(&LMS_TO_OKLAB, map3(lms, f64::cbrt))
}

fn polar_to_rect(l: f64, c: f64, h: f64) -> [f64; 3] {
    let h = h.to_radians();
    [l, c * h.cos(), c * h.sin()]
}

fn rect_to_polar(l: f64, a: f64, b: f64, achromatic: f64) -> [f64; 3] {
    let c = (a * a + b * b).sqrt();
    let h = if c <= achromatic {
        f64::NAN
    } else {
        let h = b.atan2(a).to_degrees();
        if h < 0.0 { h + 360.0 } else { h }
    };
    [l, c, h]
}

/// HSL → sRGB (Color 4 §7.1). `s`, `l` on the 0–100 scale.
fn hsl_to_srgb(h: f64, s: f64, l: f64) -> [f64; 3] {
    let h = h.rem_euclid(360.0);
    let s = s / 100.0;
    let l = l / 100.0;
    let f = |n: f64| {
        let k = (n + h / 30.0) % 12.0;
        let a = s * l.min(1.0 - l);
        l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    };
    [f(0.0), f(8.0), f(4.0)]
}

fn srgb_to_hsl(rgb: [f64; 3]) -> [f64; 3] {
    let [r, g, b] = rgb;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (min + max) / 2.0;
    let d = max - min;
    let mut h = f64::NAN;
    let mut s = 0.0;
    if d != 0.0 {
        s = if l == 0.0 || l == 1.0 {
            0.0
        } else {
            (max - l) / l.min(1.0 - l)
        };
        h = if max == r {
            (g - b) / d + if g < b { 6.0 } else { 0.0 }
        } else if max == g {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        };
        h *= 60.0;
    }
    if s < 0.0 {
        h += 180.0;
        s = s.abs();
    }
    if h >= 360.0 {
        h -= 360.0;
    }
    [h, s * 100.0, l * 100.0]
}

fn hwb_to_srgb(h: f64, w: f64, b: f64) -> [f64; 3] {
    let w = w / 100.0;
    let b = b / 100.0;
    if w + b >= 1.0 {
        let g = w / (w + b);
        return [g, g, g];
    }
    let rgb = hsl_to_srgb(h, 100.0, 50.0);
    map3_with(rgb, |v| v * (1.0 - w - b) + w)
}

fn map3_with(v: [f64; 3], f: impl Fn(f64) -> f64) -> [f64; 3] {
    [f(v[0]), f(v[1]), f(v[2])]
}

fn srgb_to_hwb(rgb: [f64; 3]) -> [f64; 3] {
    let hsl = srgb_to_hsl(rgb);
    let w = rgb[0].min(rgb[1]).min(rgb[2]);
    let b = 1.0 - rgb[0].max(rgb[1]).max(rgb[2]);
    [hsl[0], w * 100.0, b * 100.0]
}

impl AbsColor {
    fn comps(self) -> [f64; 3] {
        map3_with(
            [
                f64::from(self.c[0]),
                f64::from(self.c[1]),
                f64::from(self.c[2]),
            ],
            |v| if v.is_nan() { 0.0 } else { v },
        )
    }

    /// Convert to CIE XYZ (D65).
    pub(crate) fn to_xyz(self) -> [f64; 3] {
        let c = self.comps();
        match self.space {
            Space::Srgb => mul(&SRGB_TO_XYZ, map3(c, srgb_decode)),
            Space::SrgbLinear => mul(&SRGB_TO_XYZ, c),
            Space::DisplayP3 => mul(&P3_TO_XYZ, map3(c, srgb_decode)),
            Space::A98Rgb => mul(&A98_TO_XYZ, map3(c, a98_decode)),
            Space::ProphotoRgb => mul(
                &D50_TO_D65,
                mul(&PROPHOTO_TO_XYZ50, map3(c, prophoto_decode)),
            ),
            Space::Rec2020 => mul(&REC2020_TO_XYZ, map3(c, rec2020_decode)),
            Space::XyzD50 => mul(&D50_TO_D65, c),
            Space::XyzD65 => c,
            Space::Lab => mul(&D50_TO_D65, lab_to_xyz50(c[0], c[1], c[2])),
            Space::Lch => {
                let [l, a, b] = polar_to_rect(c[0], c[1], c[2]);
                mul(&D50_TO_D65, lab_to_xyz50(l, a, b))
            }
            Space::Oklab => oklab_to_xyz(c[0], c[1], c[2]),
            Space::Oklch => {
                let [l, a, b] = polar_to_rect(c[0], c[1], c[2]);
                oklab_to_xyz(l, a, b)
            }
            Space::Hsl => mul(
                &SRGB_TO_XYZ,
                map3(hsl_to_srgb(c[0], c[1], c[2]), srgb_decode),
            ),
            Space::Hwb => mul(
                &SRGB_TO_XYZ,
                map3(hwb_to_srgb(c[0], c[1], c[2]), srgb_decode),
            ),
        }
    }

    /// Convert from CIE XYZ (D65) into `space`.
    pub(crate) fn from_xyz(space: Space, xyz: [f64; 3], alpha: f32) -> AbsColor {
        let c = match space {
            Space::Srgb => map3(mul(&XYZ_TO_SRGB, xyz), srgb_encode),
            Space::SrgbLinear => mul(&XYZ_TO_SRGB, xyz),
            Space::DisplayP3 => map3(mul(&XYZ_TO_P3, xyz), srgb_encode),
            Space::A98Rgb => map3(mul(&XYZ_TO_A98, xyz), a98_encode),
            Space::ProphotoRgb => map3(
                mul(&XYZ50_TO_PROPHOTO, mul(&D65_TO_D50, xyz)),
                prophoto_encode,
            ),
            Space::Rec2020 => map3(mul(&XYZ_TO_REC2020, xyz), rec2020_encode),
            Space::XyzD50 => mul(&D65_TO_D50, xyz),
            Space::XyzD65 => xyz,
            Space::Lab => xyz50_to_lab(mul(&D65_TO_D50, xyz)),
            Space::Lch => {
                let [l, a, b] = xyz50_to_lab(mul(&D65_TO_D50, xyz));
                rect_to_polar(l, a, b, 0.0015)
            }
            Space::Oklab => xyz_to_oklab(xyz),
            Space::Oklch => {
                let [l, a, b] = xyz_to_oklab(xyz);
                rect_to_polar(l, a, b, 0.000_004)
            }
            Space::Hsl => srgb_to_hsl(map3(mul(&XYZ_TO_SRGB, xyz), srgb_encode)),
            Space::Hwb => srgb_to_hwb(map3(mul(&XYZ_TO_SRGB, xyz), srgb_encode)),
        };
        AbsColor {
            space,
            c: [c[0] as f32, c[1] as f32, c[2] as f32],
            alpha,
        }
    }

    pub(crate) fn convert(self, space: Space) -> AbsColor {
        if space == self.space {
            return self;
        }
        // Keep hues and other analogous components exact for the common
        // sRGB-family round trips.
        let mut out = AbsColor::from_xyz(space, self.to_xyz(), self.alpha);
        if let (Some(a), Some(b)) = (self.space.hue_index(), space.hue_index())
            && self.c[a].is_nan()
        {
            out.c[b] = f32::NAN;
        }
        out
    }

    /// sRGB, gamut-mapped (Color 4 §13.2) for colors from other spaces;
    /// legacy sRGB-based colors (rgb, hsl, hwb) are clipped.
    pub(crate) fn to_srgb(self) -> Color {
        let alpha = if self.alpha.is_nan() {
            0.0
        } else {
            self.alpha.clamp(0.0, 1.0)
        };
        let rgb = match self.space {
            Space::Srgb => self.comps(),
            Space::Hsl => {
                let c = self.comps();
                hsl_to_srgb(c[0], c[1], c[2])
            }
            Space::Hwb => {
                let c = self.comps();
                hwb_to_srgb(c[0], c[1], c[2])
            }
            _ => gamut_map_srgb(self.to_xyz()),
        };
        let q = |v: f64| {
            if v.is_nan() {
                0.0
            } else {
                v.clamp(0.0, 1.0) as f32
            }
        };
        Color::new(q(rgb[0]), q(rgb[1]), q(rgb[2]), alpha)
    }
}

fn srgb_abs(c: Color) -> AbsColor {
    AbsColor {
        space: Space::Srgb,
        c: [c.r, c.g, c.b],
        alpha: c.a,
    }
}

fn in_srgb_gamut(rgb: [f64; 3]) -> bool {
    const EPS: f64 = 1e-5;
    rgb.iter().all(|v| (-EPS..=1.0 + EPS).contains(v))
}

fn delta_e_ok(a: [f64; 3], b: [f64; 3]) -> f64 {
    let d = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
}

/// CSS gamut mapping to sRGB (Color 4 §13.2.2): reduce OKLCh chroma by
/// binary search until the clipped color is within a JND of the
/// unclipped one.
fn gamut_map_srgb(xyz: [f64; 3]) -> [f64; 3] {
    let rgb = map3(mul(&XYZ_TO_SRGB, xyz), srgb_encode);
    if rgb.iter().any(|v| v.is_nan()) {
        return [0.0; 3];
    }
    if in_srgb_gamut(rgb) {
        return rgb;
    }
    let lab = xyz_to_oklab(xyz);
    let [l, c, h] = rect_to_polar(lab[0], lab[1], lab[2], 0.0);
    if l >= 1.0 {
        return [1.0; 3];
    }
    if l <= 0.0 {
        return [0.0; 3];
    }
    const JND: f64 = 0.02;
    const EPS: f64 = 0.0001;
    let h = if h.is_nan() { 0.0 } else { h };
    let to_rgb = |c: f64| map3(mul(&XYZ_TO_SRGB, oklab_to_xyz_polar(l, c, h)), srgb_encode);
    let clip = |rgb: [f64; 3]| map3(rgb, |v| v.clamp(0.0, 1.0));
    let oklab_of = |rgb: [f64; 3]| xyz_to_oklab(mul(&SRGB_TO_XYZ, map3(rgb, srgb_decode)));
    let current_lab = |c: f64| polar_to_rect(l, c, h);
    let mut clipped = clip(rgb);
    if delta_e_ok(oklab_of(clipped), lab) < JND {
        return clipped;
    }
    let mut min = 0.0;
    let mut max = c;
    let mut min_in_gamut = true;
    let mut iterations = 0;
    while max - min > EPS && iterations < 64 {
        iterations += 1;
        let chroma = (min + max) / 2.0;
        let current = to_rgb(chroma);
        if min_in_gamut && in_srgb_gamut(current) {
            min = chroma;
            continue;
        }
        clipped = clip(current);
        let e = delta_e_ok(oklab_of(clipped), current_lab(chroma));
        if e < JND {
            if JND - e < EPS {
                return clipped;
            }
            min_in_gamut = false;
            min = chroma;
        } else {
            max = chroma;
        }
    }
    clipped
}

fn oklab_to_xyz_polar(l: f64, c: f64, h: f64) -> [f64; 3] {
    let [l, a, b] = polar_to_rect(l, c, h);
    oklab_to_xyz(l, a, b)
}

// ---------------------------------------------------------------------------
// color-mix() (CSS Color 5 §2) and interpolation (Color 4 §12)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HueMethod {
    Shorter,
    Longer,
    Increasing,
    Decreasing,
}

impl HueMethod {
    /// The `<hue-interpolation-method>` keyword.
    pub(crate) fn css_name(self) -> &'static str {
        match self {
            HueMethod::Shorter => "shorter",
            HueMethod::Longer => "longer",
            HueMethod::Increasing => "increasing",
            HueMethod::Decreasing => "decreasing",
        }
    }
}

/// `<color-interpolation-method>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Interpolation {
    pub space: Space,
    pub hue: HueMethod,
}

impl Default for Interpolation {
    fn default() -> Self {
        Interpolation {
            space: Space::Oklab,
            hue: HueMethod::Shorter,
        }
    }
}

const INTERPOLATION_SPACES: &[(&str, Space)] = &[
    ("srgb", Space::Srgb),
    ("srgb-linear", Space::SrgbLinear),
    ("display-p3", Space::DisplayP3),
    ("a98-rgb", Space::A98Rgb),
    ("prophoto-rgb", Space::ProphotoRgb),
    ("rec2020", Space::Rec2020),
    ("lab", Space::Lab),
    ("oklab", Space::Oklab),
    ("xyz", Space::XyzD65),
    ("xyz-d50", Space::XyzD50),
    ("xyz-d65", Space::XyzD65),
    ("hsl", Space::Hsl),
    ("hwb", Space::Hwb),
    ("lch", Space::Lch),
    ("oklch", Space::Oklch),
];

/// `<color-interpolation-method> = in [ <rectangular-color-space> |
/// <polar-color-space> <hue-interpolation-method>? ]` (Color 4 §12.1).
pub(crate) fn parse_interpolation(i: &mut Input<'_>) -> PResult<Interpolation> {
    i.try_parse(|i| {
        i.expect_ident_matching("in")?;
        let space = i.try_keyword(INTERPOLATION_SPACES).ok_or(ParseError)?;
        let mut hue = HueMethod::Shorter;
        if space.hue_index().is_some()
            && let Some(m) = i.try_keyword(&[
                ("shorter", HueMethod::Shorter),
                ("longer", HueMethod::Longer),
                ("increasing", HueMethod::Increasing),
                ("decreasing", HueMethod::Decreasing),
            ])
        {
            i.expect_ident_matching("hue")?;
            hue = m;
        }
        Ok(Interpolation { space, hue })
    })
}

/// Interpolate two colors at `t` (0 = a, 1 = b) in premultiplied alpha
/// (Color 4 §12.3), with hue fixup (§12.4).
pub(crate) fn interpolate(m: Interpolation, a: AbsColor, b: AbsColor, t: f32) -> AbsColor {
    let mut a = a.convert(m.space);
    let mut b = b.convert(m.space);
    // Missing components take the other color's value (§12.2).
    for k in 0..3 {
        if a.c[k].is_nan() {
            a.c[k] = b.c[k];
        }
        if b.c[k].is_nan() {
            b.c[k] = a.c[k];
        }
    }
    if a.alpha.is_nan() {
        a.alpha = b.alpha;
    }
    if b.alpha.is_nan() {
        b.alpha = a.alpha;
    }
    let zero = |v: f32| if v.is_nan() { 0.0 } else { v };
    let hue = m.space.hue_index();
    if let Some(h) = hue {
        let (mut h1, mut h2) = (zero(a.c[h]), zero(b.c[h]));
        h1 = h1.rem_euclid(360.0);
        h2 = h2.rem_euclid(360.0);
        let d = h2 - h1;
        match m.hue {
            HueMethod::Shorter => {
                if d > 180.0 {
                    h1 += 360.0;
                } else if d < -180.0 {
                    h2 += 360.0;
                }
            }
            HueMethod::Longer => {
                if 0.0 < d && d < 180.0 {
                    h1 += 360.0;
                } else if -180.0 < d && d <= 0.0 {
                    h2 += 360.0;
                }
            }
            HueMethod::Increasing => {
                if d < 0.0 {
                    h2 += 360.0;
                }
            }
            HueMethod::Decreasing => {
                if 0.0 < d {
                    h1 += 360.0;
                }
            }
        }
        a.c[h] = h1;
        b.c[h] = h2;
    }
    let (aa, ba) = (zero(a.alpha), zero(b.alpha));
    let alpha = aa + (ba - aa) * t;
    let mut c = [0.0f32; 3];
    for (k, out) in c.iter_mut().enumerate() {
        let (x, y) = (zero(a.c[k]), zero(b.c[k]));
        *out = if Some(k) == hue {
            x + (y - x) * t
        } else {
            let v = x * aa + (y * ba - x * aa) * t;
            if alpha == 0.0 { v } else { v / alpha }
        };
    }
    if let Some(h) = hue {
        c[h] = c[h].rem_euclid(360.0);
    }
    AbsColor {
        space: m.space,
        c,
        alpha,
    }
}

fn mix(m: Interpolation, a: AbsColor, b: AbsColor, weight_a: f32, alpha_mult: f32) -> Color {
    let mut out = interpolate(m, a, b, 1.0 - weight_a);
    out.alpha *= alpha_mult;
    out.to_srgb()
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// `<color>` (CSS Color 4 §4.1).
pub(crate) fn parse_color(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<SpecColor> {
    i.try_parse(|i| parse_color_inner(i, cx, 0))
}

/// Maximum nesting of color functions (`color-mix(in srgb,
/// color-mix(...))`, relative colors).
const MAX_COLOR_DEPTH: u32 = 16;

fn parse_color_inner(i: &mut Input<'_>, cx: &ParseCx<'_>, depth: u32) -> PResult<SpecColor> {
    if depth > MAX_COLOR_DEPTH {
        return Err(ParseError);
    }
    let start = i.position();
    let v = i.next().ok_or(ParseError)?;
    match v {
        ComponentValue::Token(Token::Hash(s, _)) => parse_hex(s).map(SpecColor::Abs),
        ComponentValue::Token(Token::Ident(name)) => {
            if name.eq_ignore_ascii_case("currentcolor") {
                return Ok(SpecColor::CurrentColor);
            }
            if name.eq_ignore_ascii_case("transparent") {
                return Ok(SpecColor::TRANSPARENT);
            }
            if let Some((k, c)) = named_keyword(name).or_else(|| system_keyword(name)) {
                return Ok(SpecColor::Keyword(c, k));
            }
            if cx.quirky_color {
                i.reset(start);
                return parse_quirky_color(i).map(SpecColor::Abs);
            }
            Err(ParseError)
        }
        ComponentValue::Token(Token::Number(_) | Token::Dimension(..)) if cx.quirky_color => {
            i.reset(start);
            parse_quirky_color(i).map(SpecColor::Abs)
        }
        ComponentValue::Function { name, args } => {
            let lname = name.to_ascii_lowercase();
            let inner = ParseCx {
                quirky_color: false,
                quirky_length: false,
                ..*cx
            };
            match lname.as_str() {
                "light-dark" => Input::parse_nested(args, |a| {
                    let l = parse_color_inner(a, &inner, depth + 1)?;
                    a.expect_comma()?;
                    let d = parse_color_inner(a, &inner, depth + 1)?;
                    Ok(SpecColor::LightDark(Box::new(l), Box::new(d)))
                }),
                "color-mix" => Input::parse_nested(args, |a| parse_color_mix(a, &inner, depth)),
                _ => parse_color_function(&lname, args, &inner, depth)
                    .map(|c| SpecColor::Abs(c.to_srgb())),
            }
        }
        _ => Err(ParseError),
    }
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// `<hex-color>` (Color 4 §5.2): 3, 4, 6 or 8 hexadecimal digits.
pub(crate) fn parse_hex(s: &str) -> PResult<Color> {
    let d: Vec<u8> = s
        .bytes()
        .map(hex_digit)
        .collect::<Option<_>>()
        .ok_or(ParseError)?;
    let (r, g, b, a) = match *d.as_slice() {
        [r, g, b] => (r * 17, g * 17, b * 17, 255),
        [r, g, b, a] => (r * 17, g * 17, b * 17, a * 17),
        [r1, r2, g1, g2, b1, b2] => (r1 * 16 + r2, g1 * 16 + g2, b1 * 16 + b2, 255),
        [r1, r2, g1, g2, b1, b2, a1, a2] => {
            (r1 * 16 + r2, g1 * 16 + g2, b1 * 16 + b2, a1 * 16 + a2)
        }
        _ => return Err(ParseError),
    };
    Ok(Color::from_rgba8(r, g, b, a))
}

/// `<quirky-color>` (Color 4 Appendix B): hashless hex colors in quirks
/// mode for `color`, `background-color` and the `border-*-color`
/// properties.
fn parse_quirky_color(i: &mut Input<'_>) -> PResult<Color> {
    let digits = match i.next() {
        Some(ComponentValue::Token(Token::Ident(s))) => {
            if s.len() != 3 && s.len() != 6 {
                return Err(ParseError);
            }
            s.to_string()
        }
        Some(ComponentValue::Token(Token::Number(n))) if n.is_integer && !n.has_sign => {
            format!("{:06}", n.value as i64)
        }
        Some(ComponentValue::Token(Token::Dimension(n, unit))) if n.is_integer && !n.has_sign => {
            let s = format!("{}{}", n.value as i64, unit);
            format!("{s:0>6}")
        }
        _ => return Err(ParseError),
    };
    if digits.len() != 3 && digits.len() != 6 {
        return Err(ParseError);
    }
    parse_hex(&digits)
}

/// The 148 named colors (Color 4 §6.1), sorted for binary search.
const NAMED_COLORS: &[(&str, u32)] = &[
    ("aliceblue", 0xf0f8ff),
    ("antiquewhite", 0xfaebd7),
    ("aqua", 0x00ffff),
    ("aquamarine", 0x7fffd4),
    ("azure", 0xf0ffff),
    ("beige", 0xf5f5dc),
    ("bisque", 0xffe4c4),
    ("black", 0x000000),
    ("blanchedalmond", 0xffebcd),
    ("blue", 0x0000ff),
    ("blueviolet", 0x8a2be2),
    ("brown", 0xa52a2a),
    ("burlywood", 0xdeb887),
    ("cadetblue", 0x5f9ea0),
    ("chartreuse", 0x7fff00),
    ("chocolate", 0xd2691e),
    ("coral", 0xff7f50),
    ("cornflowerblue", 0x6495ed),
    ("cornsilk", 0xfff8dc),
    ("crimson", 0xdc143c),
    ("cyan", 0x00ffff),
    ("darkblue", 0x00008b),
    ("darkcyan", 0x008b8b),
    ("darkgoldenrod", 0xb8860b),
    ("darkgray", 0xa9a9a9),
    ("darkgreen", 0x006400),
    ("darkgrey", 0xa9a9a9),
    ("darkkhaki", 0xbdb76b),
    ("darkmagenta", 0x8b008b),
    ("darkolivegreen", 0x556b2f),
    ("darkorange", 0xff8c00),
    ("darkorchid", 0x9932cc),
    ("darkred", 0x8b0000),
    ("darksalmon", 0xe9967a),
    ("darkseagreen", 0x8fbc8f),
    ("darkslateblue", 0x483d8b),
    ("darkslategray", 0x2f4f4f),
    ("darkslategrey", 0x2f4f4f),
    ("darkturquoise", 0x00ced1),
    ("darkviolet", 0x9400d3),
    ("deeppink", 0xff1493),
    ("deepskyblue", 0x00bfff),
    ("dimgray", 0x696969),
    ("dimgrey", 0x696969),
    ("dodgerblue", 0x1e90ff),
    ("firebrick", 0xb22222),
    ("floralwhite", 0xfffaf0),
    ("forestgreen", 0x228b22),
    ("fuchsia", 0xff00ff),
    ("gainsboro", 0xdcdcdc),
    ("ghostwhite", 0xf8f8ff),
    ("gold", 0xffd700),
    ("goldenrod", 0xdaa520),
    ("gray", 0x808080),
    ("green", 0x008000),
    ("greenyellow", 0xadff2f),
    ("grey", 0x808080),
    ("honeydew", 0xf0fff0),
    ("hotpink", 0xff69b4),
    ("indianred", 0xcd5c5c),
    ("indigo", 0x4b0082),
    ("ivory", 0xfffff0),
    ("khaki", 0xf0e68c),
    ("lavender", 0xe6e6fa),
    ("lavenderblush", 0xfff0f5),
    ("lawngreen", 0x7cfc00),
    ("lemonchiffon", 0xfffacd),
    ("lightblue", 0xadd8e6),
    ("lightcoral", 0xf08080),
    ("lightcyan", 0xe0ffff),
    ("lightgoldenrodyellow", 0xfafad2),
    ("lightgray", 0xd3d3d3),
    ("lightgreen", 0x90ee90),
    ("lightgrey", 0xd3d3d3),
    ("lightpink", 0xffb6c1),
    ("lightsalmon", 0xffa07a),
    ("lightseagreen", 0x20b2aa),
    ("lightskyblue", 0x87cefa),
    ("lightslategray", 0x778899),
    ("lightslategrey", 0x778899),
    ("lightsteelblue", 0xb0c4de),
    ("lightyellow", 0xffffe0),
    ("lime", 0x00ff00),
    ("limegreen", 0x32cd32),
    ("linen", 0xfaf0e6),
    ("magenta", 0xff00ff),
    ("maroon", 0x800000),
    ("mediumaquamarine", 0x66cdaa),
    ("mediumblue", 0x0000cd),
    ("mediumorchid", 0xba55d3),
    ("mediumpurple", 0x9370db),
    ("mediumseagreen", 0x3cb371),
    ("mediumslateblue", 0x7b68ee),
    ("mediumspringgreen", 0x00fa9a),
    ("mediumturquoise", 0x48d1cc),
    ("mediumvioletred", 0xc71585),
    ("midnightblue", 0x191970),
    ("mintcream", 0xf5fffa),
    ("mistyrose", 0xffe4e1),
    ("moccasin", 0xffe4b5),
    ("navajowhite", 0xffdead),
    ("navy", 0x000080),
    ("oldlace", 0xfdf5e6),
    ("olive", 0x808000),
    ("olivedrab", 0x6b8e23),
    ("orange", 0xffa500),
    ("orangered", 0xff4500),
    ("orchid", 0xda70d6),
    ("palegoldenrod", 0xeee8aa),
    ("palegreen", 0x98fb98),
    ("paleturquoise", 0xafeeee),
    ("palevioletred", 0xdb7093),
    ("papayawhip", 0xffefd5),
    ("peachpuff", 0xffdab9),
    ("peru", 0xcd853f),
    ("pink", 0xffc0cb),
    ("plum", 0xdda0dd),
    ("powderblue", 0xb0e0e6),
    ("purple", 0x800080),
    ("rebeccapurple", 0x663399),
    ("red", 0xff0000),
    ("rosybrown", 0xbc8f8f),
    ("royalblue", 0x4169e1),
    ("saddlebrown", 0x8b4513),
    ("salmon", 0xfa8072),
    ("sandybrown", 0xf4a460),
    ("seagreen", 0x2e8b57),
    ("seashell", 0xfff5ee),
    ("sienna", 0xa0522d),
    ("silver", 0xc0c0c0),
    ("skyblue", 0x87ceeb),
    ("slateblue", 0x6a5acd),
    ("slategray", 0x708090),
    ("slategrey", 0x708090),
    ("snow", 0xfffafa),
    ("springgreen", 0x00ff7f),
    ("steelblue", 0x4682b4),
    ("tan", 0xd2b48c),
    ("teal", 0x008080),
    ("thistle", 0xd8bfd8),
    ("tomato", 0xff6347),
    ("turquoise", 0x40e0d0),
    ("violet", 0xee82ee),
    ("wheat", 0xf5deb3),
    ("white", 0xffffff),
    ("whitesmoke", 0xf5f5f5),
    ("yellow", 0xffff00),
    ("yellowgreen", 0x9acd32),
];

/// Number of named colors (Color 4 §6.1 lists 148).
#[cfg(test)]
pub(crate) const NAMED_COLOR_COUNT: usize = NAMED_COLORS.len();

/// Lower-case `name` into a stack buffer (names are short ASCII).
fn lower<'b>(name: &str, buf: &'b mut [u8; 32]) -> Option<&'b str> {
    let bytes = name.as_bytes();
    if bytes.len() > buf.len() || !name.is_ascii() {
        return None;
    }
    for (d, s) in buf.iter_mut().zip(bytes) {
        *d = s.to_ascii_lowercase();
    }
    std::str::from_utf8(&buf[..bytes.len()]).ok()
}

/// A named color with its keyword (lookup is ASCII case-insensitive).
fn named_keyword(name: &str) -> Option<(ColorKeyword, Color)> {
    let mut buf = [0u8; 32];
    let l = lower(name, &mut buf)?;
    let idx = NAMED_COLORS.binary_search_by(|(n, _)| (*n).cmp(l)).ok()?;
    let (_, rgb) = NAMED_COLORS.get(idx)?;
    Some((
        ColorKeyword(u8::try_from(idx).ok()?),
        Color::from_hex_rgb(*rgb),
    ))
}

/// System colors (Color 4 §6.2), light color-scheme values, plus the
/// deprecated system colors mapped as §6.2.1 requires.
const SYSTEM_COLORS: &[(&str, u32)] = &[
    ("accentcolor", 0x0075ff),
    ("accentcolortext", 0xffffff),
    ("activetext", 0xff0000),
    ("buttonborder", 0x767676),
    ("buttonface", 0xefefef),
    ("buttontext", 0x000000),
    ("canvas", 0xffffff),
    ("canvastext", 0x000000),
    ("field", 0xffffff),
    ("fieldtext", 0x000000),
    ("graytext", 0x808080),
    ("highlight", 0xb5d5ff),
    ("highlighttext", 0x000000),
    ("linktext", 0x0000ee),
    ("mark", 0xffff00),
    ("marktext", 0x000000),
    ("selecteditem", 0x0075ff),
    ("selecteditemtext", 0xffffff),
    ("visitedtext", 0x551a8b),
    // Deprecated system colors (§6.2.1).
    ("activeborder", 0x767676),
    ("activecaption", 0xffffff),
    ("appworkspace", 0xffffff),
    ("background", 0xffffff),
    ("buttonhighlight", 0xefefef),
    ("buttonshadow", 0xefefef),
    ("captiontext", 0x000000),
    ("inactiveborder", 0x767676),
    ("inactivecaption", 0xffffff),
    ("inactivecaptiontext", 0x808080),
    ("infobackground", 0xffffff),
    ("infotext", 0x000000),
    ("menu", 0xffffff),
    ("menutext", 0x000000),
    ("scrollbar", 0xffffff),
    ("threeddarkshadow", 0x767676),
    ("threedface", 0xefefef),
    ("threedhighlight", 0x767676),
    ("threedlightshadow", 0x767676),
    ("threedshadow", 0x767676),
    ("window", 0xffffff),
    ("windowframe", 0x767676),
    ("windowtext", 0x000000),
    // Widely used non-standard aliases (browsers' UA sheets and pages).
    ("-webkit-link", 0x0000ee),
    ("-webkit-focus-ring-color", 0x101010),
    ("-webkit-activelink", 0xff0000),
    ("-webkit-text", 0x000000),
];

// The keyword index space (named, then system colors) must leave
// `ColorKeyword::TRANSPARENT` free.
const _: () = assert!(NAMED_COLORS.len() + SYSTEM_COLORS.len() < u8::MAX as usize);

/// A system color with its keyword (lookup is ASCII case-insensitive).
fn system_keyword(name: &str) -> Option<(ColorKeyword, Color)> {
    let idx = SYSTEM_COLORS
        .iter()
        .position(|(n, _)| name.eq_ignore_ascii_case(n))?;
    let (_, rgb) = SYSTEM_COLORS.get(idx)?;
    let k = u8::try_from(NAMED_COLORS.len() + idx).ok()?;
    Some((ColorKeyword(k), Color::from_hex_rgb(*rgb)))
}

/// One color-function component: number/percentage/`none`, scaled so that
/// `100%` = `pct_scale`; clamped by `clamp_to`.
fn component(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    channels: Option<Channels<'_>>,
    pct_scale: f32,
    allow_number: bool,
    allow_percent: bool,
) -> PResult<f32> {
    if i.try_ident("none") {
        return Ok(f32::NAN);
    }
    let v = parse_number_or_percentage_channels(i, cx, Range::All, channels)?;
    match &v {
        NumberOrPercent::Number(_) if !allow_number => return Err(ParseError),
        NumberOrPercent::Percent(_) if !allow_percent => return Err(ParseError),
        _ => {}
    }
    match v.constant(pct_scale) {
        Some(c) => Ok(c),
        // Relative units inside color components (`calc(1em / 1px)`)
        // resolve against nothing: report and reject.
        None => {
            let _ = v.compute(&NoRelativeUnits, pct_scale);
            report(
                CompatArea::Css,
                "relative units in color components",
                "math function with font- or viewport-relative units in a color",
            );
            Err(ParseError)
        }
    }
}

fn hue_component(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    channels: Option<Channels<'_>>,
) -> PResult<f32> {
    if i.try_ident("none") {
        return Ok(f32::NAN);
    }
    parse_hue(i, cx, channels)
}

/// `/ <alpha-value>`; `default` when absent.
fn alpha_component(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    channels: Option<Channels<'_>>,
    legacy: bool,
    default: f32,
) -> PResult<f32> {
    let present = if legacy {
        i.try_comma()
    } else {
        i.try_delim('/')
    };
    if !present {
        return Ok(default);
    }
    if !legacy && i.try_ident("none") {
        return Ok(f32::NAN);
    }
    let v = parse_number_or_percentage_channels(i, cx, Range::All, channels)?;
    let a = v.constant(1.0).ok_or(ParseError)?;
    Ok(a.clamp(0.0, 1.0))
}

fn clamp_nan(v: f32, lo: f32, hi: f32) -> f32 {
    if v.is_nan() { v } else { v.clamp(lo, hi) }
}

/// Parse `rgb()`, `hsl()`, `hwb()`, `lab()`, `lch()`, `oklab()`,
/// `oklch()` or `color()` (Color 4 §§5–10), including relative color
/// syntax (Color 5 §4) with an absolute origin color.
fn parse_color_function(
    name: &str,
    args: &[ComponentValue],
    cx: &ParseCx<'_>,
    depth: u32,
) -> PResult<AbsColor> {
    Input::parse_nested(args, |i| {
        // Relative color syntax.
        let mut origin: Option<AbsColor> = None;
        if i.try_ident("from") {
            let o = parse_color_inner(i, cx, depth + 1)?;
            let Some(c) = o.is_abs() else {
                report(
                    CompatArea::Css,
                    "relative color syntax with currentcolor or light-dark() origin",
                    name,
                );
                return Err(ParseError);
            };
            origin = Some(srgb_abs(c));
        }
        match name {
            "rgb" | "rgba" => parse_rgb(i, cx, origin),
            "hsl" | "hsla" => parse_hsl_hwb(i, cx, origin, Space::Hsl),
            "hwb" => parse_hsl_hwb(i, cx, origin, Space::Hwb),
            "lab" => parse_lab_like(i, cx, origin, Space::Lab),
            "lch" => parse_lab_like(i, cx, origin, Space::Lch),
            "oklab" => parse_lab_like(i, cx, origin, Space::Oklab),
            "oklch" => parse_lab_like(i, cx, origin, Space::Oklch),
            "color" => parse_color_fn(i, cx, origin),
            // CSS Color 5 defines no relative syntax for device-cmyk().
            "device-cmyk" if origin.is_none() => parse_device_cmyk(i, cx),
            _ => {
                if name.starts_with("-webkit-") {
                    report(CompatArea::Css, "prefixed color function", name);
                }
                Err(ParseError)
            }
        }
    })
}

fn rgb_channels(o: &AbsColor) -> [(&'static str, f32); 4] {
    let c = o.convert(Space::Srgb);
    [
        ("r", c.c[0] * 255.0),
        ("g", c.c[1] * 255.0),
        ("b", c.c[2] * 255.0),
        ("alpha", o.alpha),
    ]
}

fn parse_rgb(i: &mut Input<'_>, cx: &ParseCx<'_>, origin: Option<AbsColor>) -> PResult<AbsColor> {
    let ch = origin.as_ref().map(rgb_channels);
    let chs: Option<Channels<'_>> = ch.as_ref().map(|c| c.as_slice());
    let default_alpha = origin.map_or(1.0, |o| o.alpha);
    // Legacy syntax: comma-separated, all numbers or all percentages.
    if origin.is_none() {
        let legacy = i.try_parse(|i| {
            let first = parse_number_or_percentage_channels(i, cx, Range::All, None)?;
            if !matches!(i.peek(), Some(ComponentValue::Token(Token::Comma))) {
                return Err(ParseError);
            }
            let is_pct = matches!(first, NumberOrPercent::Percent(_));
            let mut c = [first.constant(255.0).ok_or(ParseError)?, 0.0, 0.0];
            for slot in c.iter_mut().skip(1) {
                i.expect_comma()?;
                let v = parse_number_or_percentage_channels(i, cx, Range::All, None)?;
                if matches!(v, NumberOrPercent::Percent(_)) != is_pct {
                    return Err(ParseError);
                }
                *slot = v.constant(255.0).ok_or(ParseError)?;
            }
            let a = alpha_component(i, cx, None, true, 1.0)?;
            Ok(AbsColor {
                space: Space::Srgb,
                c: c.map(|v| v.clamp(0.0, 255.0) / 255.0),
                alpha: a,
            })
        });
        if legacy.is_ok() {
            return legacy;
        }
    }
    let mut c = [0.0f32; 3];
    for slot in &mut c {
        *slot = component(i, cx, chs, 255.0, true, true)?;
    }
    let a = alpha_component(i, cx, chs, false, default_alpha)?;
    Ok(AbsColor {
        space: Space::Srgb,
        c: c.map(|v| clamp_nan(v, 0.0, 255.0) / 255.0),
        alpha: a,
    })
}

fn parse_hsl_hwb(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    origin: Option<AbsColor>,
    space: Space,
) -> PResult<AbsColor> {
    let ch = origin.map(|o| {
        let c = o.convert(space);
        let names = if space == Space::Hsl {
            ["h", "s", "l"]
        } else {
            ["h", "w", "b"]
        };
        let zero = |v: f32| if v.is_nan() { 0.0 } else { v };
        [
            (names[0], zero(c.c[0])),
            (names[1], zero(c.c[1])),
            (names[2], zero(c.c[2])),
            ("alpha", o.alpha),
        ]
    });
    let chs: Option<Channels<'_>> = ch.as_ref().map(|c| c.as_slice());
    let default_alpha = origin.map_or(1.0, |o| o.alpha);
    if origin.is_none() && space == Space::Hsl {
        let legacy = i.try_parse(|i| {
            let h = parse_hue(i, cx, None)?;
            i.expect_comma()?;
            let s = super::numeric::parse_percentage(i, cx, Range::All)?
                .constant()
                .ok_or(ParseError)?;
            i.expect_comma()?;
            let l = super::numeric::parse_percentage(i, cx, Range::All)?
                .constant()
                .ok_or(ParseError)?;
            let a = alpha_component(i, cx, None, true, 1.0)?;
            Ok(AbsColor {
                space,
                c: [h, s.max(0.0), l],
                alpha: a,
            })
        });
        if legacy.is_ok() {
            return legacy;
        }
    }
    let h = hue_component(i, cx, chs)?;
    let a1 = component(i, cx, chs, 100.0, true, true)?;
    let a2 = component(i, cx, chs, 100.0, true, true)?;
    let a = alpha_component(i, cx, chs, false, default_alpha)?;
    let a1 = if space == Space::Hsl && a1 < 0.0 {
        0.0
    } else {
        a1
    };
    Ok(AbsColor {
        space,
        c: [h, a1, a2],
        alpha: a,
    })
}

fn parse_lab_like(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    origin: Option<AbsColor>,
    space: Space,
) -> PResult<AbsColor> {
    // (L scale and max, component scales) per Color 4 §§8.1–8.4, 9.
    let (l_scale, l_max, ab_scale) = match space {
        Space::Lab | Space::Lch => (
            100.0,
            100.0,
            if space == Space::Lab { 125.0 } else { 150.0 },
        ),
        _ => (1.0, 1.0, 0.4),
    };
    let polar = matches!(space, Space::Lch | Space::Oklch);
    let ch = origin.map(|o| {
        let c = o.convert(space);
        let zero = |v: f32| if v.is_nan() { 0.0 } else { v };
        let names = if polar {
            ["l", "c", "h"]
        } else {
            ["l", "a", "b"]
        };
        [
            (names[0], zero(c.c[0])),
            (names[1], zero(c.c[1])),
            (names[2], zero(c.c[2])),
            ("alpha", o.alpha),
        ]
    });
    let chs: Option<Channels<'_>> = ch.as_ref().map(|c| c.as_slice());
    let default_alpha = origin.map_or(1.0, |o| o.alpha);
    let l = clamp_nan(component(i, cx, chs, l_scale, true, true)?, 0.0, l_max);
    let (c1, c2) = if polar {
        let c = component(i, cx, chs, ab_scale, true, true)?;
        let c = if c < 0.0 { 0.0 } else { c };
        (c, hue_component(i, cx, chs)?)
    } else {
        (
            component(i, cx, chs, ab_scale, true, true)?,
            component(i, cx, chs, ab_scale, true, true)?,
        )
    };
    let a = alpha_component(i, cx, chs, false, default_alpha)?;
    Ok(AbsColor {
        space,
        c: [l, c1, c2],
        alpha: a,
    })
}

fn parse_color_fn(
    i: &mut Input<'_>,
    cx: &ParseCx<'_>,
    origin: Option<AbsColor>,
) -> PResult<AbsColor> {
    const SPACES: &[(&str, Space)] = &[
        ("srgb", Space::Srgb),
        ("srgb-linear", Space::SrgbLinear),
        ("display-p3", Space::DisplayP3),
        ("a98-rgb", Space::A98Rgb),
        ("prophoto-rgb", Space::ProphotoRgb),
        ("rec2020", Space::Rec2020),
        ("xyz", Space::XyzD65),
        ("xyz-d50", Space::XyzD50),
        ("xyz-d65", Space::XyzD65),
    ];
    let space = i.try_keyword(SPACES).ok_or(ParseError)?;
    let xyz = matches!(space, Space::XyzD50 | Space::XyzD65);
    let ch = origin.map(|o| {
        let c = o.convert(space);
        let names = if xyz {
            ["x", "y", "z"]
        } else {
            ["r", "g", "b"]
        };
        [
            (names[0], c.c[0]),
            (names[1], c.c[1]),
            (names[2], c.c[2]),
            ("alpha", o.alpha),
        ]
    });
    let chs: Option<Channels<'_>> = ch.as_ref().map(|c| c.as_slice());
    let default_alpha = origin.map_or(1.0, |o| o.alpha);
    let mut c = [0.0f32; 3];
    for slot in &mut c {
        *slot = component(i, cx, chs, 1.0, true, true)?;
    }
    let a = alpha_component(i, cx, chs, false, default_alpha)?;
    Ok(AbsColor { space, c, alpha: a })
}

/// `device-cmyk()` (CSS Color 5 §14.2):
/// `device-cmyk( <number>#{4} )` or `device-cmyk( <cmyk-component>{4} [ /
/// [ <alpha-value> | none ] ]? )`, `<cmyk-component> = <number> |
/// <percentage> | none`, components clamped to [0, 1]. Without a CMYK
/// color profile (`@color-profile device-cmyk` is not supported), the color
/// is converted to sRGB naively (§14.3), as the spec prescribes.
fn parse_device_cmyk(i: &mut Input<'_>, cx: &ParseCx<'_>) -> PResult<AbsColor> {
    let legacy = i.try_parse(|i| {
        let mut c = [0.0f32; 4];
        for (k, slot) in c.iter_mut().enumerate() {
            if k > 0 {
                i.expect_comma()?;
            }
            *slot = component(i, cx, None, 1.0, true, false)?;
            if slot.is_nan() {
                return Err(ParseError);
            }
        }
        Ok(c)
    });
    let (cmyk, alpha) = match legacy {
        Ok(c) => (c, 1.0),
        Err(_) => {
            let mut c = [0.0f32; 4];
            for slot in &mut c {
                *slot = component(i, cx, None, 1.0, true, true)?;
            }
            (c, alpha_component(i, cx, None, false, 1.0)?)
        }
    };
    let [cyan, magenta, yellow, black] =
        cmyk.map(|v| if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) });
    let to_rgb = |v: f32| 1.0 - (v * (1.0 - black) + black).min(1.0);
    Ok(AbsColor {
        space: Space::Srgb,
        c: [to_rgb(cyan), to_rgb(magenta), to_rgb(yellow)],
        alpha: if alpha.is_nan() { 0.0 } else { alpha },
    })
}

/// `color-mix( <color-interpolation-method>? , [ <color> && <percentage
/// [0,100]>? ]#{2} )` (CSS Color 5 §2.1); the interpolation method
/// defaults to `in oklab`.
fn parse_color_mix(i: &mut Input<'_>, cx: &ParseCx<'_>, depth: u32) -> PResult<SpecColor> {
    let method = match parse_interpolation(i) {
        Ok(m) => {
            i.expect_comma()?;
            m
        }
        Err(_) => Interpolation::default(),
    };
    let item = |i: &mut Input<'_>| -> PResult<(SpecColor, Option<f32>)> {
        let mut pct = i
            .try_parse(|i| super::numeric::parse_percentage(i, cx, Range::NonNegative))
            .ok();
        let c = parse_color_inner(i, cx, depth + 1)?;
        if pct.is_none() {
            pct = i
                .try_parse(|i| super::numeric::parse_percentage(i, cx, Range::NonNegative))
                .ok();
        }
        let p = match pct {
            Some(p) => {
                let v = p.constant().ok_or(ParseError)?;
                if !(0.0..=100.0).contains(&v) {
                    return Err(ParseError);
                }
                Some(v)
            }
            None => None,
        };
        Ok((c, p))
    };
    let (a, pa) = item(i)?;
    i.expect_comma()?;
    let (b, pb) = item(i)?;
    // Percentage normalization (Color 5 §2.1).
    let (p1, p2) = match (pa, pb) {
        (None, None) => (50.0, 50.0),
        (Some(p), None) => (p, 100.0 - p),
        (None, Some(p)) => (100.0 - p, p),
        (Some(x), Some(y)) => (x, y),
    };
    let sum = p1 + p2;
    if sum <= 0.0 {
        return Err(ParseError);
    }
    let alpha_mult = if sum < 100.0 { sum / 100.0 } else { 1.0 };
    let weight_a = p1 / sum;
    if let (Some(ca), Some(cb)) = (a.is_abs(), b.is_abs()) {
        return Ok(SpecColor::Abs(mix(
            method,
            srgb_abs(ca),
            srgb_abs(cb),
            weight_a,
            alpha_mult,
        )));
    }
    Ok(SpecColor::Mix(Box::new(ColorMix {
        method,
        a,
        b,
        weight_a,
        alpha_mult,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_component_values;
    use crate::properties::ParserContext;

    fn parse(s: &str) -> Option<SpecColor> {
        let ctx = ParserContext::default();
        let cx = ParseCx::new(&ctx);
        let v = parse_component_values(s);
        let mut i = Input::new(&v);
        let c = parse_color(&mut i, &cx).ok()?;
        i.is_exhausted().then_some(c)
    }

    fn rgba8(s: &str) -> Option<[u8; 4]> {
        match parse(s)? {
            SpecColor::Abs(c) | SpecColor::Keyword(c, _) => Some(c.to_rgba8()),
            _ => None,
        }
    }

    #[test]
    fn named_and_hex() {
        assert_eq!(NAMED_COLOR_COUNT, 148);
        assert!(NAMED_COLORS.windows(2).all(|w| w[0].0 < w[1].0));
        assert_eq!(rgba8("RebeccaPurple"), Some([0x66, 0x33, 0x99, 255]));
        assert_eq!(rgba8("transparent"), Some([0, 0, 0, 0]));
        assert_eq!(rgba8("#f00"), Some([255, 0, 0, 255]));
        assert_eq!(rgba8("#f008"), Some([255, 0, 0, 0x88]));
        assert_eq!(rgba8("#00ff0080"), Some([0, 255, 0, 0x80]));
        assert_eq!(rgba8("#12345"), None);
        assert_eq!(parse("currentColor"), Some(SpecColor::CurrentColor));
        assert_eq!(rgba8("Canvas"), Some([255, 255, 255, 255]));
        assert_eq!(rgba8("ButtonFace"), Some([0xef, 0xef, 0xef, 255]));
    }

    #[test]
    fn rgb_hsl_hwb() {
        // CSS Color 4 §5.1 and §7 examples.
        assert_eq!(rgba8("rgb(255, 0, 0)"), Some([255, 0, 0, 255]));
        assert_eq!(rgba8("rgb(100%, 0%, 0%)"), Some([255, 0, 0, 255]));
        assert_eq!(rgba8("rgb(100%, 0, 0)"), None, "legacy syntax cannot mix");
        assert_eq!(rgba8("rgb(255 0 0 / 50%)"), Some([255, 0, 0, 128]));
        assert_eq!(rgba8("rgba(255 0 0 / 0.5)"), Some([255, 0, 0, 128]));
        assert_eq!(rgba8("rgb(300 -5 0)"), Some([255, 0, 0, 255]));
        assert_eq!(rgba8("rgb(none 255 none)"), Some([0, 255, 0, 255]));
        assert_eq!(rgba8("rgb(255, 0, 0, none)"), None);
        assert_eq!(rgba8("rgb(calc(200 + 55) 0 0)"), Some([255, 0, 0, 255]));
        assert_eq!(rgba8("hsl(120, 100%, 50%)"), Some([0, 255, 0, 255]));
        assert_eq!(rgba8("hsl(120deg 100% 25%)"), Some([0, 128, 0, 255]));
        assert_eq!(
            rgba8("hsla(0.5turn 100 50 / 0.5)"),
            Some([0, 255, 255, 128])
        );
        assert_eq!(rgba8("hwb(0 0% 0%)"), Some([255, 0, 0, 255]));
        assert_eq!(rgba8("hwb(0 60% 60%)"), Some([128, 128, 128, 255]));
    }

    #[test]
    fn lab_oklab_color_function() {
        // Color 4 §8 examples, converted to sRGB.
        assert_eq!(rgba8("lab(100 0 0)"), Some([255, 255, 255, 255]));
        assert_eq!(rgba8("lab(0% 0 0)"), Some([0, 0, 0, 255]));
        assert_eq!(
            rgba8("oklab(0.627955 0.224863 0.125846)"),
            Some([255, 0, 0, 255])
        );
        assert_eq!(
            rgba8("oklch(62.7955% 0.257683 29.2339)"),
            Some([255, 0, 0, 255])
        );
        assert_eq!(
            rgba8("lch(54.2917 106.839 40.8526)"),
            Some([255, 0, 0, 255])
        );
        assert_eq!(rgba8("color(srgb 1 0 0)"), Some([255, 0, 0, 255]));
        assert_eq!(
            rgba8("color(srgb-linear 0.2142 0.2142 0.2142)"),
            Some([128, 128, 128, 255])
        );
        assert_eq!(
            rgba8("color(xyz-d65 0.95047 1 1.08883)"),
            Some([255, 255, 255, 255])
        );
        assert_eq!(
            rgba8("color(xyz-d50 0.9642 1 0.8251)"),
            Some([255, 255, 255, 255])
        );
        assert_eq!(rgba8("color(display-p3 1 1 1)"), Some([255, 255, 255, 255]));
        assert_eq!(rgba8("color(rec2020 0 0 0)"), Some([0, 0, 0, 255]));
        assert_eq!(rgba8("color(a98-rgb 1 1 1)"), Some([255, 255, 255, 255]));
        assert_eq!(
            rgba8("color(prophoto-rgb 1 1 1)"),
            Some([255, 255, 255, 255])
        );
        // display-p3 red is outside sRGB: gamut mapped (not clipped) to a
        // red that keeps the hue.
        let [r, g, b, _] = rgba8("color(display-p3 1 0 0)").unwrap();
        assert!(r == 255 && g < 40 && b < 40, "{r} {g} {b}");
        assert_eq!(rgba8("color(foo 1 0 0)"), None);
    }

    #[test]
    fn device_cmyk() {
        // CSS Color 5 §14.3 naive conversion.
        assert_eq!(rgba8("device-cmyk(0 0 0 1)"), Some([0, 0, 0, 255]));
        assert_eq!(rgba8("device-cmyk(0 0 0 0)"), Some([255, 255, 255, 255]));
        assert_eq!(
            rgba8("device-cmyk(0 81% 81% 30%)"),
            Some([179, 34, 34, 255])
        );
        assert_eq!(
            rgba8("device-cmyk(0, 0.81, 0.81, 0.3)"),
            Some([179, 34, 34, 255])
        );
        assert_eq!(
            rgba8("device-cmyk(1 0 0 0 / 50%)"),
            Some([0, 255, 255, 128])
        );
        assert_eq!(rgba8("device-cmyk(none 0 0 130%)"), Some([0, 0, 0, 255]));
        assert_eq!(rgba8("device-cmyk(0, 81%, 81%, 30%)"), None);
        assert_eq!(rgba8("device-cmyk(0, 0, 0, 0, 1)"), None);
        assert_eq!(rgba8("device-cmyk(0 0 0)"), None);
        assert_eq!(rgba8("device-cmyk(from red c m y k)"), None);
    }

    #[test]
    fn mix_light_dark_relative() {
        assert_eq!(
            rgba8("color-mix(in srgb, red, blue)"),
            Some([128, 0, 128, 255])
        );
        assert_eq!(
            rgba8("color-mix(in srgb, red 25%, blue)"),
            Some([64, 0, 191, 255])
        );
        assert_eq!(
            rgba8("color-mix(in srgb, red 20%, blue 20%)"),
            Some([128, 0, 128, 102])
        );
        assert_eq!(
            rgba8("color-mix(in srgb, transparent, red)"),
            Some([255, 0, 0, 128]),
            "premultiplied interpolation"
        );
        assert!(rgba8("color-mix(in oklch longer hue, red, blue)").is_some());
        assert!(matches!(
            parse("color-mix(in srgb, currentcolor, red)"),
            Some(SpecColor::Mix(_))
        ));
        let ld = parse("light-dark(white, black)").unwrap();
        assert_eq!(
            ld.compute(false, Color::BLACK),
            ColorValue::Rgba(Color::WHITE)
        );
        assert_eq!(
            ld.compute(true, Color::BLACK),
            ColorValue::Rgba(Color::BLACK)
        );
        assert_eq!(rgba8("rgb(from red r g b / 50%)"), Some([255, 0, 0, 128]));
        assert_eq!(
            rgba8("rgb(from #ff0000 calc(r / 2) g b)"),
            Some([128, 0, 0, 255])
        );
        assert_eq!(
            rgba8("hsl(from red calc(h + 120) s l)"),
            Some([0, 255, 0, 255])
        );
        assert_eq!(parse("rgb(from currentcolor r g b)"), None);
    }

    #[test]
    fn quirky_colors_need_the_flag() {
        let ctx = ParserContext {
            quirks: true,
            ..Default::default()
        };
        let mut cx = ParseCx::new(&ctx);
        cx.quirky_color = true;
        for (s, want) in [
            ("ff0000", [255, 0, 0, 255]),
            ("f00", [255, 0, 0, 255]),
            ("123456", [0x12, 0x34, 0x56, 255]),
            ("00ff00", [0, 255, 0, 255]),
            // A dimension token: "0" + "f0", padded to six digits
            // (Color 4 Appendix B).
            ("0f0", [0, 0, 0xf0, 255]),
            ("1", [0, 0, 1, 255]),
        ] {
            let v = parse_component_values(s);
            let mut i = Input::new(&v);
            let c = parse_color(&mut i, &cx).unwrap_or_else(|_| panic!("{s}"));
            assert_eq!(
                c,
                SpecColor::Abs(Color::from_rgba8(want[0], want[1], want[2], want[3])),
                "{s}"
            );
        }
        assert_eq!(rgba8("ff0000"), None);
    }
}
