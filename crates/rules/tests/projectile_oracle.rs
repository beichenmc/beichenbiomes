//! Projectile launch against vanilla 26.3, with the expected bits taken from `VanillaProjectileOracle` (run by
//! `tools/parity/test_projectile_parity.py --seed 7`; the case and oracle line are quoted above each test).

use mc_data::math::Vec3;
use mc_random::LegacyRandomSource;
use mc_rules::projectile as proj;
use rand::RngCore;

/// The `nextDouble` stream of a `LegacyRandomSource` as a `rand` generator (see `parity-probe/src/projectile.rs`).
struct JavaDoubles(LegacyRandomSource);

impl RngCore for JavaDoubles {
    fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    fn next_u64(&mut self) -> u64 {
        ((self.0.next_double() * 9_007_199_254_740_992.0) as u64) << 11
    }

    fn fill_bytes(&mut self, dst: &mut [u8]) {
        for byte in dst {
            *byte = (self.next_u64() >> 56) as u8;
        }
    }
}

/// Case 0: `{"op": "power", "ticks": 20}` → `value pow=3f800000 fire=1 crit=1`.
#[test]
fn full_draw_is_a_crit_shot() {
    assert_eq!(proj::bow_power_for_time(20).to_bits(), 0x3f80_0000);
    assert_eq!(proj::bow_release(20), Some(true));
}

/// Case 346: `{"op": "crossbow_charge", "qc": 2, "ticks": 12}` → `value dur=15 pow=3f4ccccd`.
#[test]
fn quick_charge_two_shortens_the_charge_to_fifteen_ticks() {
    assert_eq!(proj::crossbow_charge_duration(2), 15);
    assert_eq!(proj::crossbow_power_for_time(12, 2).to_bits(), 0x3f4c_cccd);
}

/// Case 16: `{"op": "riptide", "strength": 3.0, "x_rot": -4.662299156188965, "y_rot": 59.09479522705078}` →
/// `value dx=c00485fc60000000 dy=3fcf2f78e0000000 dz=3ff8936420000000` (the push onto a zero velocity).
#[test]
fn riptide_launch_matches_vanilla_mth_tables() {
    let launch = proj::riptide_push(-4.662_299_156_188_965, 59.094_795_227_050_78, 3.0);
    assert_eq!((0.0 + launch.x).to_bits(), 0xc004_85fc_6000_0000);
    assert_eq!((0.0 + launch.y).to_bits(), 0x3fcf_2f78_e000_0000);
    assert_eq!((0.0 + launch.z).to_bits(), 0x3ff8_9364_2000_0000);
}

/// Case 82: `{"op": "multishot", "count": 7, "max_angle": 30.0}` →
/// `value angles=00000000,c1200000,41200000,c1a00000,41a00000,c1f00000,41f00000`.
#[test]
fn multishot_fan_of_seven() {
    let angles: Vec<u32> = proj::multishot_angles(7, 30.0).into_iter().map(f32::to_bits).collect();
    assert_eq!(angles, [0x0000_0000, 0xc120_0000, 0x4120_0000, 0xc1a0_0000, 0x41a0_0000, 0xc1f0_0000, 0x41f0_0000]);
}

/// Case 64: a splash potion thrown at `offset -20`, `pow 0.5`, with the shooter's client movement (`known`, zero
/// y) and `on_ground` false: `value dx=3fc7c08e781829b2 dy=3fd92a5c91274ea0 dz=3fd2374a0f4e2e7e yaw=4192f17f
/// pitch=4251823d rng=3fe3732fed27508f`. The yaw and pitch go through `Mth.atan2`.
#[test]
fn splash_potion_launch_uses_vanilla_trig_and_atan2() {
    let mut rng = JavaDoubles(LegacyRandomSource::new(1_045_885_675_049));
    let shooter = Vec3::new(f64::from(0.090_063_594_281_674_28_f32), 0.0, f64::from(-0.002_999_055_897_817_015_6_f32));
    let (delta, yaw, pitch) = proj::shoot_from_rotation(
        -45.777_687_072_753_906,
        -19.060_001_373_291_016,
        -20.0,
        0.5,
        1.0,
        shooter,
        false,
        false,
        &mut rng,
    );
    assert_eq!(delta.x.to_bits(), 0x3fc7_c08e_7818_29b2);
    assert_eq!(delta.y.to_bits(), 0x3fd9_2a5c_9127_4ea0);
    assert_eq!(delta.z.to_bits(), 0x3fd2_374a_0f4e_2e7e);
    assert_eq!(yaw.to_bits(), 0x4192_f17f);
    assert_eq!(pitch.to_bits(), 0x4251_823d);
    assert_eq!(rng.0.next_double().to_bits(), 0x3fe3_732f_ed27_508f);
}

/// Case 676: a crossbow shot at `angle -10` from a shooter at yaw 96.89 (level pitch), `pow 1.8374520540237427`:
/// `value dx=bffbe43df082660d dy=bf45635bfb98a863 dz=bfe1a450956ae75f yaw=c2d71994 pitch=bca79017 rng=3fe5e3bc7c254dcc`.
/// The view vector is turned about the up vector through JOML's quaternion, not yawed (CrossbowItem).
#[test]
fn crossbow_shot_turns_the_view_about_the_up_vector() {
    let mut rng = JavaDoubles(LegacyRandomSource::new(695_500_883_306));
    let aim = proj::crossbow_shot_vector(0.0, 96.893_356_323_242_19, -10.0);
    let delta = proj::shoot(aim, 1.837_452_054_023_742_7, 1.0, &mut rng);
    let (yaw, pitch) = proj::shot_rotation(delta);
    assert_eq!(delta.x.to_bits(), 0xbffb_e43d_f082_660d);
    assert_eq!(delta.y.to_bits(), 0xbf45_635b_fb98_a863);
    assert_eq!(delta.z.to_bits(), 0xbfe1_a450_956a_e75f);
    assert_eq!(yaw.to_bits(), 0xc2d7_1994);
    assert_eq!(pitch.to_bits(), 0xbca7_9017);
    assert_eq!(rng.0.next_double().to_bits(), 0x3fe5_e3bc_7c25_4dcc);
}

/// `AbstractArrow.tick` lerps even a falling arrow with no horizontal motion: `Mth.atan2(0, 0) = 0`, so its yaw
/// turns 20% toward 0 (90 -> 72) and its pitch toward -90 (0 -> -18). The old server path skipped this at zero speed.
#[test]
fn facing_lerps_toward_mth_atan2_even_at_rest() {
    let (x_rot, y_rot) = proj::facing(0.0, 90.0, Vec3::new(0.0, -1.0, 0.0));
    assert!((x_rot - -18.0).abs() < 1e-3, "pitch {x_rot}");
    assert!((y_rot - 72.0).abs() < 1e-4, "yaw {y_rot}");
}

/// `Projectile.lerpRotation` (`Projectile`) wraps the target into `[rot_o - 180, rot_o + 180)` first, so a
/// turn from 170 to -170 goes the short way: rot_o becomes -190 and the result is -190 + 0.2 * 20 = -186.
#[test]
fn lerp_rotation_takes_the_short_way() {
    assert_eq!(proj::lerp_rotation(170.0, -170.0), -186.0);
}
