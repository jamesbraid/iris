//! GE7 lighting and fog (HLE), fed by libglcore EXPRESS.
//!
//! libglcore loads the GE's lighting state through:
//! - key/value parameter pairs on 0x080 (GE parameter address, value; both
//!   floats): 4 = first enabled light, 5 = select light slot, 6 = next
//!   light of the selected slot (-1 = end), 10 = number of enabled lights,
//!   2/3 = front specular table scale/start, 24/25 = back, 7 = table slot for
//!   the next table upload (0 front specular, 1 back, 2 + n spot of light
//!   n), 29/30 = spot table scale/start, 31 = light owning the spot table
//!   (-1 = the selected light has no spot);
//! - light-model pairs on 0x085: 6 = local viewer (3/4/5 select GE lighting
//!   variants; not needed here, see `per_light_ambient`);
//! - tables: specular (128 floats, 0x074) and spot (32 floats, 0x086) of
//!   pow(x, exponent) for x = start + i / scale; entry 0 is 0;
//! - per selected light: ambient 0x0E5, diffuse 0x101, specular 0x102 (RGB),
//!   position 0x07F (eye space; w = 0: normalized direction to the light),
//!   spot direction 0x084, attenuation 0x109 (linear, quadratic, constant);
//! - materials (front / back): emission 0x076/0x077, ambient 0x078/0x079,
//!   diffuse RGBA 0x07A/0x07B, specular 0x07C/0x07D;
//! - 0x075: scene ambient = model ambient, plus the sum of the enabled
//!   lights' ambient when there are no local lights, no local viewer and no
//!   two-sided lighting;
//! - 0x081: colour material (param 1 emission 2 ambient 3 diffuse 4 specular
//!   5 ambient+diffuse; face 0 front 1 back 2 both; enable);
//! - 0x10E: 0.0; DATA lighting on; 0x0D4: 1.0; DATA two-sided;
//! - IRIS GL (libgl.so) sends one light colour, 0x07E (RGB), for diffuse and
//!   specular (LCOLOR) instead of 0x101/0x102;
//! - fog: 0x027 enable, 0x028 = mode (0 linear, 1 EXP, 2 EXP2), word 1,
//!   word 2, RGB; applied per vertex, see `fog_factor`.
//!
//! This file is the loader: it decodes those ports into the shared GL
//! core's `Lighting` (`crate::dev::gl::light`), which evaluates the OpenGL
//! 1.1 lighting equation per vertex. On GR2 the specular and spot factors
//! always come from the uploaded tables (the exponents are only known
//! through them), and the scene ambient is folded the way
//! libglcore decides (`refold`).

use super::f;
use crate::dev::gl::light::{norm, Light, Lighting, MAX_LIGHTS, SPEC_N, SPOT_N};

pub const T_LIGHT_KEYED: u32 = 0x080;
pub const T_MODEL_PARAM: u32 = 0x085;
pub const T_SPEC_POWER_TABLE: u32 = 0x074;
pub const T_SPOT_POWER_TABLE: u32 = 0x086;
pub const T_SCENE_AMBIENT: u32 = 0x075;
pub const T_MAT_FIRST: u32 = 0x076;
pub const T_MAT_LAST: u32 = 0x07d;
pub const T_LIGHT_AMB_RGB: u32 = 0x0e5;
pub const T_LIGHT_DIF_RGB: u32 = 0x101;
pub const T_LIGHT_SPC_RGB: u32 = 0x102;
/// IRIS GL light colour (LCOLOR): diffuse and specular of the selected light.
pub const T_IRIS_LCOLOR: u32 = 0x07e;
pub const T_LIGHT_POS_EYE: u32 = 0x07f;
pub const T_SPOT_AXIS: u32 = 0x084;
pub const T_LIGHT_FALLOFF: u32 = 0x109;
pub const T_MATERIAL_TRACK: u32 = 0x081;
pub const T_MATERIAL_COMMIT: u32 = 0x083;
pub const T_LIGHT_ENABLE: u32 = 0x10e;
pub const T_TWO_SIDE_ON: u32 = 0x0d4;
pub const T_NORM_ON: u32 = 0x0e3;
pub const T_NORM_ON_ALT: u32 = 0x082;
pub const T_FOG_ON: u32 = 0x027;
pub const T_FOG_PARAMS: u32 = 0x028;
/// The GE7 fog table is exp(-FOG_STEP * i) for i 0..=62, then 0.0 at 63 and 64
/// (constants block; software expectation, closed form inferred).
const FOG_STEP: f32 = 0.086_582_24;


/// Where the GE's lighting loads are going: the selected light (0x080 5),
/// the table being uploaded and how far (0x080 7), and the light owning the
/// spot table parameters (0x080 31). Plain data, valid zeroed after `init`.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct Loader {
    cur: i32,
    table_slot: i32,
    table_pos: u32,
    spot_light: i32,
}

fn light_mut(lt: &mut Lighting, i: i32) -> Option<&mut Light> {
    if (0..MAX_LIGHTS as i32).contains(&i) { Some(&mut lt.lights[i as usize]) } else { None }
}

/// libglcore folds the lights' ambient into 0x075 unless there are local
/// lights, a local viewer or two-sided lighting.
/// Kept current after every load, since any of those can change.
fn refold(lt: &mut Lighting) {
    let per_light = lt.local_viewer != 0 || lt.two_sided != 0 || lt.enabled().any(|l| l.pos[3] != 0.0);
    lt.ambient_folded = (!per_light) as u32;
}

fn fog_table(i: u32) -> f32 {
    if i >= 63 { 0.0 } else { (-FOG_STEP * i as f32).exp() }
}

/// GE7 fog factor at `z` = -d, the eye depth (positive in front, negative behind), 1 = unfogged.
/// EXP and EXP2 index the table at 64 * word1 * z or 64 * (word1 * z)^2 (inferred), clamped to 0..63.
pub fn fog_factor(lt: &Lighting, z: f32) -> f32 {
    let x = match lt.fog_mode {
        0 => return lt.fog_factor(z),
        1 => 64.0 * lt.fog_a * z,
        _ => 64.0 * (lt.fog_a * z) * (lt.fog_a * z),
    };
    let x = x.max(0.0).min(63.0);
    let n = x as u32;
    let (lo, hi) = (fog_table(n), fog_table(n + 1));
    lo + (x - n as f32) * (hi - lo)
}

/// Lit colours of a vertex. The board builds the eye position from three matrix rows
/// and never divides by w (inferred), so w is hidden from the shared core, which divides.
pub fn light_vertex(lt: &Lighting, eye: [f32; 4], n: [f32; 3], color: [f32; 4]) -> ([f32; 4], [f32; 4]) {
    lt.light_vertex([eye[0], eye[1], eye[2], 1.0], n, color)
}

/// Fog a vertex colour: c' = f * c + (1 - f) * fog colour, alpha untouched.
pub fn fog_color(lt: &Lighting, eye: [f32; 4], c: [f32; 4]) -> [f32; 4] {
    if lt.fog_on == 0 {
        return c;
    }
    // The board's d is eye z, no divide by w, no abs (inferred from a dot product of clip words).
    let f = fog_factor(lt, -eye[2]);
    let fc = lt.fog_color;
    [f * c[0] + (1.0 - f) * fc[0], f * c[1] + (1.0 - f) * fc[1], f * c[2] + (1.0 - f) * fc[2], c[3]]
}

/// Words a lighting/fog port takes (None: not a lighting port).
pub fn port_words(tok: u32) -> Option<u32> {
    Some(match tok {
        T_LIGHT_KEYED | T_MODEL_PARAM => 2,
        T_SCENE_AMBIENT | T_LIGHT_AMB_RGB | T_LIGHT_DIF_RGB | T_LIGHT_SPC_RGB | T_SPOT_AXIS
        | T_LIGHT_FALLOFF | T_MATERIAL_TRACK | T_IRIS_LCOLOR => 3,
        0x07a | 0x07b | T_LIGHT_POS_EYE => 4,
        T_MAT_FIRST..=T_MAT_LAST => 3,
        T_FOG_PARAMS => 6,
        T_SPEC_POWER_TABLE | T_SPOT_POWER_TABLE => 1,
        _ => return None,
    })
}

/// Single-word lighting commands. Returns false if not one.
pub fn command(lt: &mut Lighting, tok: u32, a: &[u32]) -> bool {
    match tok {
        T_LIGHT_ENABLE => lt.on = a[1] & 1,
        T_TWO_SIDE_ON => lt.two_sided = a[1] & 1,
        T_NORM_ON | T_NORM_ON_ALT => lt.normalize = a[0] & 1,
        T_FOG_ON => lt.fog_on = a[0] & 1,
        T_MATERIAL_COMMIT => {}
        _ => return false,
    }
    refold(lt);
    true
}

impl Loader {
    /// `lt` freshly `Lighting::init`ed: the GE's starting state. Unlike
    /// OpenGL's initial state the scene ambient and light 0's colours start
    /// at 0 (libglcore loads them; kept as the HLE has always had them).
    pub fn init(&mut self, lt: &mut Lighting) {
        self.cur = -1;
        self.table_slot = 0;
        self.table_pos = 0;
        self.spot_light = -1;
        lt.amb_sum = [0.0; 3];
        lt.lights[0].diffuse = [0.0; 3];
        lt.lights[0].specular = [0.0; 3];
        for m in lt.mat.iter_mut() {
            m.spec_table = 1;
        }
        for l in lt.lights.iter_mut() {
            l.spot_table = 1;
        }
        refold(lt);
    }

    /// A complete port write (`b` holds `port_words(tok)` words).
    pub fn port(&mut self, lt: &mut Lighting, tok: u32, b: &[u32]) {
        let v3 = |b: &[u32]| [f(b[0]), f(b[1]), f(b[2])];
        match tok {
            T_LIGHT_KEYED => self.param(lt, f(b[0]), f(b[1])),
            T_MODEL_PARAM => {
                if f(b[0]) as i32 == 6 {
                    lt.local_viewer = (f(b[1]) != 0.0) as u32;
                }
            }
            T_SCENE_AMBIENT => lt.amb_sum = v3(b),
            T_MAT_FIRST..=T_MAT_LAST => {
                let face = ((tok - T_MAT_FIRST) & 1) as usize;
                let m = &mut lt.mat[face];
                match (tok - T_MAT_FIRST) / 2 {
                    0 => m.emission = v3(b),
                    1 => m.ambient = v3(b),
                    2 => m.diffuse = [f(b[0]), f(b[1]), f(b[2]), f(b[3])],
                    _ => m.specular = v3(b),
                }
            }
            T_LIGHT_AMB_RGB | T_LIGHT_DIF_RGB | T_LIGHT_SPC_RGB | T_LIGHT_POS_EYE | T_SPOT_AXIS
            | T_LIGHT_FALLOFF | T_IRIS_LCOLOR => {
                if let Some(l) = light_mut(lt, self.cur) {
                    match tok {
                        T_LIGHT_AMB_RGB => l.ambient = v3(b),
                        T_LIGHT_DIF_RGB => l.diffuse = v3(b),
                        T_LIGHT_SPC_RGB => l.specular = v3(b),
                        T_LIGHT_POS_EYE => l.pos = [f(b[0]), f(b[1]), f(b[2]), f(b[3])],
                        T_SPOT_AXIS => l.spot_dir = norm(v3(b)),
                        T_IRIS_LCOLOR => {
                            l.diffuse = v3(b);
                            l.specular = v3(b);
                        }
                        _ => l.atten = v3(b),
                    }
                }
            }
            T_MATERIAL_TRACK => {
                lt.cmat_param = b[0];
                lt.cmat_face = b[1];
                lt.cmat_on = b[2] & 1;
            }
            // Mode, then word 1 and word 2 as sent: linear end and
            // 1.002 / (end - start); EXP/EXP2 a density scaled for the table.
            T_FOG_PARAMS => {
                lt.fog_mode = b[0];
                lt.fog_a = f(b[1]);
                lt.fog_b = f(b[2]);
                lt.fog_color = v3(&b[3..]);
            }
            T_SPEC_POWER_TABLE | T_SPOT_POWER_TABLE => {
                let (slot, pos) = (self.table_slot, self.table_pos as usize);
                self.table_pos += 1;
                let v = f(b[0]);
                if tok == T_SPEC_POWER_TABLE && (0..2).contains(&slot) && pos < SPEC_N {
                    lt.mat[slot as usize].spec[pos] = v;
                } else if tok == T_SPOT_POWER_TABLE && pos < SPOT_N {
                    if let Some(l) = light_mut(lt, slot - 2) {
                        l.spot[pos] = v;
                    }
                }
            }
            _ => {}
        }
        refold(lt);
    }

    /// GE parameter write through 0x080.
    fn param(&mut self, lt: &mut Lighting, addr: f32, val: f32) {
        let (a, vi) = (addr as i32, val as i32);
        match a {
            2 => lt.mat[0].spec_scale = val,
            3 => lt.mat[0].spec_start = val,
            24 => lt.mat[1].spec_scale = val,
            25 => lt.mat[1].spec_start = val,
            4 => lt.head = vi,
            5 => self.cur = vi,
            6 => {
                if let Some(l) = light_mut(lt, self.cur) {
                    l.next = vi;
                }
            }
            7 => {
                self.table_slot = vi;
                self.table_pos = 0;
            }
            10 => lt.count = vi.max(0) as u32,
            31 => {
                self.spot_light = vi;
                if vi < 0 {
                    if let Some(l) = light_mut(lt, self.cur) {
                        l.spot_on = 0;
                    }
                } else if let Some(l) = light_mut(lt, vi) {
                    l.spot_on = 1;
                }
            }
            29 | 30 => {
                if let Some(l) = light_mut(lt, self.spot_light) {
                    if a == 29 { l.spot_scale = val } else { l.spot_start = val }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fw(v: f32) -> u32 {
        v.to_bits()
    }

    /// IRIS GL atlantis (libgl.so): light 0 is set up with 0x080 (5, 0),
    /// 0x07E colour (1, 1, 1) and 0x07F position (0, 1, 0, 0); without 0x07E
    /// the light contributed nothing and the fish were drawn with the scene
    /// ambient only.
    #[test]
    fn iris_lcolor_sets_diffuse_and_specular() {
        let mut lt: Lighting = unsafe { std::mem::zeroed() };
        let mut ld: Loader = unsafe { std::mem::zeroed() };
        lt.init();
        ld.init(&mut lt);
        ld.port(&mut lt, T_LIGHT_KEYED, &[fw(4.0), fw(0.0)]);
        ld.port(&mut lt, T_LIGHT_KEYED, &[fw(10.0), fw(1.0)]);
        ld.port(&mut lt, T_LIGHT_KEYED, &[fw(5.0), fw(0.0)]);
        ld.port(&mut lt, T_IRIS_LCOLOR, &[fw(1.0), fw(1.0), fw(1.0)]);
        ld.port(&mut lt, T_LIGHT_POS_EYE, &[fw(0.0), fw(1.0), fw(0.0), fw(0.0)]);
        ld.port(&mut lt, 0x07a, &[fw(0.46), fw(0.66), fw(0.795), fw(1.0)]);
        ld.port(&mut lt, 0x078, &[fw(0.0), fw(0.1), fw(0.2)]);
        ld.port(&mut lt, T_SCENE_AMBIENT, &[fw(0.4), fw(0.4), fw(0.4)]);
        assert_eq!(lt.lights[0].specular, [1.0; 3]);
        let (c, _) = lt.light_vertex([0.0, 0.0, -5.0, 1.0], [0.0, 1.0, 0.0], [1.0; 4]);
        let want = [0.46, 0.66 + 0.04, 0.795 + 0.08];
        for k in 0..3 {
            assert!((c[k] - want[k]).abs() < 1e-4, "channel {k}: {c:?} vs {want:?}");
        }
    }

    fn fog_setup(mode: u32, w1: f32, w2: f32, rgb: [f32; 3]) -> Lighting {
        let mut lt: Lighting = unsafe { std::mem::zeroed() };
        let mut ld: Loader = unsafe { std::mem::zeroed() };
        lt.init();
        ld.init(&mut lt);
        command(&mut lt, T_FOG_ON, &[1]);
        ld.port(&mut lt, T_FOG_PARAMS, &[mode, fw(w1), fw(w2), fw(rgb[0]), fw(rgb[1]), fw(rgb[2])]);
        lt
    }

    /// Behind the viewer (eye z > 0, d > 0): linear and EXP stay unfogged, EXP2 squares d and fogs
    /// like the mirrored vertex in front. Eye w does not scale d.
    #[test]
    fn fog_behind_the_viewer() {
        let white = [1.0; 3];
        let red = |lt: &Lighting, z: f32| fog_color(lt, [0.0, 0.0, z, 1.0], [0.0, 0.0, 0.0, 1.0])[0];
        let lin = fog_setup(0, 3.0, 1.002 / 2.0, white);
        let exp = fog_setup(1, 0.3 * 0.180_464_26, 0.0, white);
        let exp2 = fog_setup(2, 0.2 * 0.424_810_85, 0.0, white);
        for lt in [&lin, &exp] {
            assert!(red(lt, -2.0) > 0.4, "in front it fogs");
            assert_eq!(red(lt, 2.0), 0.0, "behind it does not");
        }
        assert!(red(&exp2, -3.0) > 0.2);
        assert_eq!(red(&exp2, 3.0), red(&exp2, -3.0));
        let w2 = fog_color(&lin, [0.0, 0.0, -2.0, 2.0], [0.0, 0.0, 0.0, 1.0])[0];
        assert_eq!(w2, red(&lin, -2.0), "eye z is not divided by w");
    }

    /// Exact table points, a half way interpolation and the clamp: fully fogged is exactly
    /// the fog colour, and the factor falls linearly to 0 between index 62 and 63.
    #[test]
    fn fog_table_points_interpolation_and_clamp() {
        // word1 = 1 / 64 makes the table index equal to z.
        let lt = fog_setup(1, 1.0 / 64.0, 0.0, [1.0, 0.5, 0.0]);
        assert_eq!(fog_factor(&lt, 0.0), 1.0);
        assert!((fog_factor(&lt, 8.0) - (-8.0 * 0.086_582_24f32).exp()).abs() < 1e-6);
        let (a, b) = ((-3.0 * 0.086_582_24f32).exp(), (-4.0 * 0.086_582_24f32).exp());
        assert!((fog_factor(&lt, 3.5) - (a + b) / 2.0).abs() < 1e-6);
        let t62 = (-62.0 * 0.086_582_24f32).exp();
        assert!((fog_factor(&lt, 62.5) - t62 / 2.0).abs() < 1e-6);
        assert_eq!(fog_factor(&lt, 63.0), 0.0);
        assert_eq!(fog_factor(&lt, 1000.0), 0.0);
        let c = fog_color(&lt, [0.0, 0.0, -1000.0, 1.0], [0.2, 0.4, 0.6, 0.75]);
        assert_eq!(c, [1.0, 0.5, 0.0, 0.75]);
    }

    /// Each mode as libglcore sends it, a black vertex fogged to white: red is 1 - factor.
    /// Linear is exact, the table modes within interpolation error.
    #[test]
    fn fog_modes_at_three_distances_and_both_ends() {
        let eye = |z: f32| [0.0, 0.0, -z, 1.0];
        let red = |lt: &Lighting, z: f32| fog_color(lt, eye(z), [0.0, 0.0, 0.0, 1.0])[0];
        let white = [1.0; 3];
        let lin = fog_setup(0, 3.0, 1.002 / 2.0, white);
        for (z, f) in [(1.5f32, 0.7515f32), (2.0, 0.501), (2.5, 0.2505)] {
            assert!((red(&lin, z) - (1.0 - f)).abs() < 1e-5, "linear z {z}: {}", red(&lin, z));
        }
        assert_eq!(red(&lin, 0.5), 0.0, "before the start");
        assert_eq!(red(&lin, 3.0), 1.0, "at the end");
        let exp = fog_setup(1, 0.3 * 0.180_464_26, 0.0, white);
        let exp2 = fog_setup(2, 0.2 * 0.424_810_85, 0.0, white);
        for z in [1.0f32, 4.0, 8.0] {
            let f = (-0.3 * z).exp();
            assert!((red(&exp, z) - (1.0 - f)).abs() < 2e-3, "exp z {z}: {}", red(&exp, z));
        }
        for z in [1.0f32, 3.0, 6.0] {
            let f = (-(0.2 * z) * (0.2 * z)).exp();
            assert!((red(&exp2, z) - (1.0 - f)).abs() < 2e-3, "exp2 z {z}: {}", red(&exp2, z));
        }
        for lt in [&exp, &exp2] {
            assert_eq!(red(lt, 0.0), 0.0, "no distance, no fog");
            assert_eq!(red(lt, 1000.0), 1.0, "far away is the fog colour");
        }
    }
}
