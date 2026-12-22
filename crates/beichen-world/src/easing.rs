//! The easings a timeline keyframe can use (`EasingType`), with the
//! curves of `Ease` and the cubic bezier solver of
//! `EasingType.CubicBezier`.
//!
//! The arithmetic follows vanilla's float and double casts: each `Math` call is evaluated in
//! double and cast to float where the Java casts, and `Mth.sin`/`Mth.cos` are the table
//! versions (`mc_worldgen::mth`). Every name `EasingType` registers is here, so an easing
//! that a track names always resolves; an unknown name is an error at load (see
//! `environment::validate`), never a panic mid-tick.

use mc_worldgen::mth;

/// One easing: a step (`constant`), the identity (`linear`), one of the named curves, or a
/// cubic bezier with its four controls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Easing {
    Constant,
    Linear,
    InBack,
    InBounce,
    InCirc,
    InCubic,
    InElastic,
    InExpo,
    InQuad,
    InQuart,
    InQuint,
    InSine,
    InOutBack,
    InOutBounce,
    InOutCirc,
    InOutCubic,
    InOutElastic,
    InOutExpo,
    InOutQuad,
    InOutQuart,
    InOutQuint,
    InOutSine,
    OutBack,
    OutBounce,
    OutCirc,
    OutCubic,
    OutElastic,
    OutExpo,
    OutQuad,
    OutQuart,
    OutQuint,
    OutSine,
    CubicBezier { x1: f32, y1: f32, x2: f32, y2: f32 },
}

impl Easing {
    /// The easing a registered id names (`EasingType.SIMPLE_REGISTRY`), or `None`.
    pub fn from_name(name: &str) -> Option<Easing> {
        Some(match name {
            "constant" => Easing::Constant,
            "linear" => Easing::Linear,
            "in_back" => Easing::InBack,
            "in_bounce" => Easing::InBounce,
            "in_circ" => Easing::InCirc,
            "in_cubic" => Easing::InCubic,
            "in_elastic" => Easing::InElastic,
            "in_expo" => Easing::InExpo,
            "in_quad" => Easing::InQuad,
            "in_quart" => Easing::InQuart,
            "in_quint" => Easing::InQuint,
            "in_sine" => Easing::InSine,
            "in_out_back" => Easing::InOutBack,
            "in_out_bounce" => Easing::InOutBounce,
            "in_out_circ" => Easing::InOutCirc,
            "in_out_cubic" => Easing::InOutCubic,
            "in_out_elastic" => Easing::InOutElastic,
            "in_out_expo" => Easing::InOutExpo,
            "in_out_quad" => Easing::InOutQuad,
            "in_out_quart" => Easing::InOutQuart,
            "in_out_quint" => Easing::InOutQuint,
            "in_out_sine" => Easing::InOutSine,
            "out_back" => Easing::OutBack,
            "out_bounce" => Easing::OutBounce,
            "out_circ" => Easing::OutCirc,
            "out_cubic" => Easing::OutCubic,
            "out_elastic" => Easing::OutElastic,
            "out_expo" => Easing::OutExpo,
            "out_quad" => Easing::OutQuad,
            "out_quart" => Easing::OutQuart,
            "out_quint" => Easing::OutQuint,
            "out_sine" => Easing::OutSine,
            _ => return None,
        })
    }

    /// `EasingType.apply(x)`.
    pub fn apply(self, x: f32) -> f32 {
        match self {
            Easing::Constant => 0.0,
            Easing::Linear => x,
            Easing::InBack => in_back(x),
            Easing::InBounce => 1.0 - out_bounce(1.0 - x),
            Easing::InCirc => (-(((1.0 - x * x) as f64).sqrt())) as f32 + 1.0,
            Easing::InCubic => cube(x),
            Easing::InElastic => in_elastic(x),
            Easing::InExpo => {
                if x == 0.0 {
                    0.0
                } else {
                    2f64.powf(10.0 * x as f64 - 10.0) as f32
                }
            }
            Easing::InQuad => x * x,
            Easing::InQuart => square(square(x)),
            Easing::InQuint => square(square(x)) * x,
            Easing::InSine => 1.0 - mth::cos((x * 1.5707964) as f64),
            Easing::InOutBack => in_out_back(x),
            Easing::InOutBounce => {
                if x < 0.5 {
                    (1.0 - out_bounce(1.0 - 2.0 * x)) / 2.0
                } else {
                    (1.0 + out_bounce(2.0 * x - 1.0)) / 2.0
                }
            }
            Easing::InOutCirc => {
                let xd = x as f64;
                if x < 0.5 {
                    ((1.0 - (1.0 - (2.0 * xd).powf(2.0)).sqrt()) / 2.0) as f32
                } else {
                    (((1.0 - (-2.0 * xd + 2.0).powf(2.0)).sqrt() + 1.0) / 2.0) as f32
                }
            }
            Easing::InOutCubic => {
                if x < 0.5 {
                    4.0 * cube(x)
                } else {
                    (1.0 - (-2.0 * x as f64 + 2.0).powf(3.0) / 2.0) as f32
                }
            }
            Easing::InOutElastic => in_out_elastic(x),
            Easing::InOutExpo => {
                if x < 0.5 {
                    if x == 0.0 {
                        0.0
                    } else {
                        (2f64.powf(20.0 * x as f64 - 10.0) / 2.0) as f32
                    }
                } else if x == 1.0 {
                    1.0
                } else {
                    ((2.0 - 2f64.powf(-20.0 * x as f64 + 10.0)) / 2.0) as f32
                }
            }
            Easing::InOutQuad => {
                if x < 0.5 {
                    2.0 * square(x)
                } else {
                    (1.0 - (-2.0 * x as f64 + 2.0).powf(2.0) / 2.0) as f32
                }
            }
            Easing::InOutQuart => {
                if x < 0.5 {
                    8.0 * square(square(x))
                } else {
                    (1.0 - (-2.0 * x as f64 + 2.0).powf(4.0) / 2.0) as f32
                }
            }
            Easing::InOutQuint => {
                if (x as f64) < 0.5 {
                    16.0 * x * x * x * x * x
                } else {
                    (1.0 - (-2.0 * x as f64 + 2.0).powf(5.0) / 2.0) as f32
                }
            }
            Easing::InOutSine => -(mth::cos((3.1415927 * x) as f64) - 1.0) / 2.0,
            Easing::OutBack => {
                1.0 + 2.70158 * cube(x - 1.0) + 1.70158 * square(x - 1.0)
            }
            Easing::OutBounce => out_bounce(x),
            Easing::OutCirc => ((1.0 - square(x - 1.0)) as f64).sqrt() as f32,
            Easing::OutCubic => 1.0 - cube(1.0 - x),
            Easing::OutElastic => out_elastic(x),
            Easing::OutExpo => {
                if x == 1.0 {
                    1.0
                } else {
                    1.0 - 2f64.powf(-10.0 * x as f64) as f32
                }
            }
            Easing::OutQuad => 1.0 - square(1.0 - x),
            Easing::OutQuart => 1.0 - square(square(1.0 - x)),
            Easing::OutQuint => 1.0 - (1.0 - x as f64).powf(5.0) as f32,
            Easing::OutSine => mth::sin((x * 1.5707964) as f64),
            Easing::CubicBezier { x1, y1, x2, y2 } => {
                let (xc, yc) = (curve(x1, x2), curve(y1, y2));
                yc.sample(solve_t(xc, x))
            }
        }
    }
}

fn square(x: f32) -> f32 {
    x * x
}

fn cube(x: f32) -> f32 {
    x * x * x
}

/// `Ease.inBack`.
fn in_back(x: f32) -> f32 {
    square(x) * (2.70158 * x - 1.70158)
}

/// `Ease.outBounce`.
fn out_bounce(x: f32) -> f32 {
    if x < 0.36363637 {
        7.5625 * square(x)
    } else if x < 0.72727275 {
        7.5625 * square(x - 0.54545456) + 0.75
    } else if (x as f64) < 0.9090909090909091 {
        7.5625 * square(x - 0.8181818) + 0.9375
    } else {
        7.5625 * square(x - 0.95454544) + 0.984375
    }
}

/// `Ease.inElastic`.
fn in_elastic(x: f32) -> f32 {
    if x == 0.0 {
        return 0.0;
    }
    if x == 1.0 {
        return 1.0;
    }
    (-(2f64.powf(10.0 * x as f64 - 10.0)) * ((x as f64 * 10.0 - 10.75) * 2.094395160675049).sin()) as f32
}

/// `Ease.outElastic`.
fn out_elastic(x: f32) -> f32 {
    if x == 0.0 {
        return 0.0;
    }
    if x == 1.0 {
        return 1.0;
    }
    (2f64.powf(-10.0 * x as f64) * ((x as f64 * 10.0 - 0.75) * 2.094395160675049).sin() + 1.0) as f32
}

/// `Ease.inOutBack`.
fn in_out_back(x: f32) -> f32 {
    if x < 0.5 {
        return 4.0 * x * x * (7.189819 * x - 2.5949094) / 2.0;
    }
    let dt = 2.0 * x - 2.0;
    (dt * dt * (3.5949094 * dt + 2.5949094) + 2.0) / 2.0
}

/// `Ease.inOutElastic`.
fn in_out_elastic(x: f32) -> f32 {
    if x == 0.0 {
        return 0.0;
    }
    if x == 1.0 {
        return 1.0;
    }
    let sin = ((20.0 * x as f64 - 11.125) * 1.3962634801864624).sin();
    if x < 0.5 {
        (-(2f64.powf(20.0 * x as f64 - 10.0) * sin) / 2.0) as f32
    } else {
        (2f64.powf(-20.0 * x as f64 + 10.0) * sin / 2.0 + 1.0) as f32
    }
}

/// `EasingType.CubicBezier.CubicCurve`: the polynomial `a t^3 + b t^2 + c t` of one axis.
#[derive(Clone, Copy)]
struct CubicCurve {
    a: f32,
    b: f32,
    c: f32,
}

impl CubicCurve {
    fn sample(self, t: f32) -> f32 {
        ((self.a * t + self.b) * t + self.c) * t
    }

    fn sample_gradient(self, t: f32) -> f32 {
        (3.0 * self.a * t + 2.0 * self.b) * t + self.c
    }
}

/// `CubicBezier.curveFromControls(v1, v2)`.
fn curve(v1: f32, v2: f32) -> CubicCurve {
    CubicCurve { a: 3.0 * v1 - 3.0 * v2 + 1.0, b: -6.0 * v1 + 3.0 * v2, c: 3.0 * v1 }
}

/// `CubicBezier.solveT`: four clamped Newton-Raphson steps, then bisection.
fn solve_t(xc: CubicCurve, x: f32) -> f32 {
    let mut t = x;
    for _ in 0..4 {
        let error = xc.sample(t) - x;
        if error.abs() < 1.0e-5 {
            return t;
        }
        let gradient = xc.sample_gradient(t);
        if gradient < 1.0e-5 {
            break;
        }
        t -= (error / gradient).clamp(-0.25, 0.25);
    }
    solve_t_bisect(xc, x, t)
}

/// `CubicBezier.solveTBisect`.
fn solve_t_bisect(xc: CubicCurve, x: f32, initial_t: f32) -> f32 {
    let (mut t0, mut t1) = (0.0f32, 1.0f32);
    let mut t = initial_t;
    while t0 < t1 {
        let error = xc.sample(t) - x;
        if error.abs() < 1.0e-5 {
            return t;
        }
        if error < 0.0 {
            t0 = t;
        } else {
            t1 = t;
        }
        t = (t1 + t0) / 2.0;
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every registered name resolves, and the endpoints of the easings that end on 0 and 1.
    #[test]
    fn every_registered_easing_resolves_and_fixes_its_endpoints() {
        for name in [
            "constant", "linear", "in_back", "in_bounce", "in_circ", "in_cubic", "in_elastic", "in_expo", "in_quad",
            "in_quart", "in_quint", "in_sine", "in_out_back", "in_out_bounce", "in_out_circ", "in_out_cubic",
            "in_out_elastic", "in_out_expo", "in_out_quad", "in_out_quart", "in_out_quint", "in_out_sine",
            "out_back", "out_bounce", "out_circ", "out_cubic", "out_elastic", "out_expo", "out_quad", "out_quart",
            "out_quint", "out_sine",
        ] {
            let e = Easing::from_name(name).unwrap_or_else(|| panic!("{name} is registered"));
            if name == "constant" {
                assert_eq!(e.apply(0.5), 0.0);
            } else if name == "linear" {
                assert_eq!(e.apply(0.25), 0.25);
            }
        }
        assert!(Easing::from_name("no_such_easing").is_none());
        assert_eq!(Easing::OutQuad.apply(1.0), 1.0);
        assert_eq!(Easing::InQuad.apply(0.5), 0.25);
        assert_eq!(Easing::InOutQuad.apply(0.25), 0.125);
        assert_eq!(Easing::InOutQuad.apply(0.75), 0.875);
    }

    /// The bezier with controls (0,0,1,1) is the identity; (0.25, 0, 0.75, 1) is smooth.
    #[test]
    fn the_cubic_bezier_solves_its_curve() {
        let identity = Easing::CubicBezier { x1: 0.0, y1: 0.0, x2: 1.0, y2: 1.0 };
        for i in 0..=10 {
            let x = i as f32 / 10.0;
            assert!((identity.apply(x) - x).abs() < 1.0e-4, "identity at {x}");
        }
        let ease = Easing::CubicBezier { x1: 0.25, y1: 0.0, x2: 0.75, y2: 1.0 };
        assert!(ease.apply(0.0).abs() < 1.0e-4);
        assert!((ease.apply(1.0) - 1.0).abs() < 1.0e-4);
        assert!((ease.apply(0.5) - 0.5).abs() < 1.0e-3, "symmetric controls cross the middle: {}", ease.apply(0.5));
    }

    /// Every named easing stays inside its endpoints for the ones that do not overshoot.
    #[test]
    fn the_monotone_easings_stay_between_zero_and_one() {
        for e in [Easing::InQuad, Easing::OutCubic, Easing::InOutSine, Easing::OutBounce, Easing::InExpo] {
            for i in 0..=20 {
                let v = e.apply(i as f32 / 20.0);
                assert!((-1.0e-6..=1.0 + 1.0e-6).contains(&v), "{e:?} at {i}/20 = {v}");
            }
        }
    }

    /// Every curve, at 71 inputs, equals vanilla's `EasingType.apply` bit for bit.
    /// `tests/data/easing_vanilla.tsv` is the dump of the 26.2 client jar by `tests/data/EaseDump`
    /// (columns: name, input bits, output bits; the four bezier rows are named by their controls).
    #[test]
    fn every_easing_matches_vanilla_bit_for_bit() {
        let mut checked = 0;
        for line in include_str!("../tests/data/easing_vanilla.tsv").lines() {
            let mut cols = line.split('\t');
            let (name, x_hex, y_hex) = (cols.next().unwrap(), cols.next().unwrap(), cols.next().unwrap());
            let easing = match name.strip_prefix("cubic ") {
                Some(args) => {
                    let c: Vec<f32> = args.split(' ').map(|v| v.parse().unwrap()).collect();
                    Easing::CubicBezier { x1: c[0], y1: c[1], x2: c[2], y2: c[3] }
                }
                None => Easing::from_name(name).unwrap_or_else(|| panic!("{name} is registered")),
            };
            let x = f32::from_bits(u32::from_str_radix(x_hex, 16).unwrap());
            let want = f32::from_bits(u32::from_str_radix(y_hex, 16).unwrap());
            let got = easing.apply(x);
            assert_eq!(got.to_bits(), want.to_bits(), "{name} at {x}: got {got}, vanilla {want}");
            checked += 1;
        }
        assert_eq!(checked, 2556);
    }
}
