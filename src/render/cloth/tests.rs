use super::*;
use crate::vfs::{VirtualFileSystem, default_data_path};

fn quad(columns: usize, rows: usize, closed: bool) -> Vec<u32> {
    let mut indices = Vec::new();
    for r in 0..rows - 1 {
        for c in 0..if closed { columns } else { columns - 1 } {
            let (a, b) = ((r * columns + c) as u32, (r * columns + (c + 1) % columns) as u32);
            indices.extend([a, b, a + columns as u32, b, b + columns as u32, a + columns as u32]);
        }
    }
    indices
}

/// Une jupe de rayon `radius`, de la taille à l'ourlet, tenue par le bassin. `arc` : le tour qu'elle fait.
fn skirt(radius: f32, arc: f32) -> (Vec<V3>, Vec<u32>, SkinBinding) {
    let positions: Vec<V3> = (0..12).flat_map(|r| (0..40).map(move |c| {
        let angle = arc * std::f32::consts::TAU * c as f32 / if arc < 1.0 { 39.0 } else { 40.0 } + 1.7;
        [radius * angle.cos(), radius * angle.sin(), 78.0 - r as f32 * 5.0]
    })).collect();
    let skin = SkinBinding {
        bones: vec!["Bip01 Pelvis".into()],
        inverse_bind: vec![NifTransform::identity()],
        bone_of: vec![[0; 4]; positions.len()],
        weight_of: vec![[1.0, 0.0, 0.0, 0.0]; positions.len()],
    };
    (positions, quad(40, 12, arc >= 1.0), skin)
}

#[test]
fn only_what_wraps_the_legs_without_touching_them_hangs() {
    let (at, faces, skin) = skirt(12.0, 1.0);
    let pattern = Pattern::cut(&at, &faces, &skin).expect("une jupe pend");
    assert!(pattern.live.iter().all(|&live| live));
    assert!(pattern.joined[COLS * 2..COLS * 6].iter().all(|&joined| joined), "fermée, elle tient tout autour");
    assert!(pattern.follow.iter().all(|&(v, _, shares)| at[v as usize][2] < WAIST && (shares.iter().sum::<f32>() - 1.0).abs() < 1e-4));
    let (at, faces, skin) = skirt(5.0, 1.0);
    assert!(Pattern::cut(&at, &faces, &skin).is_none(), "une jambe de pantalon ne pend pas");
    let (at, faces, skin) = skirt(12.0, 0.4);
    assert!(Pattern::cut(&at, &faces, &skin).is_none(), "ni un étui");
}

#[test]
fn a_slit_keeps_the_two_sides_apart() {
    let (at, faces, skin) = skirt(15.0, 0.8);
    let pattern = Pattern::cut(&at, &faces, &skin).unwrap();
    let apart = (COLS * 3..COLS * 4).filter(|&n| !pattern.joined[n]).count();
    assert!((3..=6).contains(&apart), "{apart} colonnes sans couture");
}

#[test]
fn a_lock_lags_behind_the_head_then_settles() {
    let positions: Vec<V3> = (0..200).map(|i| {
        let angle = i as f32 * 0.61;
        [7.0 * angle.cos(), 7.0 * angle.sin(), 15.0 - i as f32 * 0.1]
    }).collect();
    let mut vertices = vec![ModelVertex { position: [0.0; 3], normal: [0.0, 0.0, 1.0], uv: [0.0; 2], color: [255, 255, 255, 200] }; 200];
    let mane = Mane::cut(&positions, &vertices).unwrap();
    assert!(mane.follow.iter().all(|&(v, ..)| positions[v as usize][2] < 9.0), "le dessus du crâne ne bouge pas");
    let head = NifTransform::identity();
    let mut locks = Locks::default();
    let mut body = Body { frame: NifTransform::identity(), wind: [0.0; 3], free: 1.0 };
    for _ in 0..30 {
        body.frame.translation[0] += 5.0;
        locks.step(&mane, &head, &body, 1.0 / 60.0);
    }
    assert!(locks.shift.iter().all(|s| s[0] < -0.5 && len(*s) <= LOCK_REACH + 1e-3), "{:?}", locks.shift);
    for _ in 0..240 {
        locks.step(&mane, &head, &body, 1.0 / 60.0);
    }
    assert!(locks.shift.iter().all(|s| len(*s) < 0.05), "{:?}", locks.shift);
    vertices.iter_mut().for_each(|v| v.color[3] = 255);
    assert!(Mane::cut(&positions, &vertices).is_none(), "une barbe n'a pas de crâne : elle ne flotte pas");
}

/// Les tenues du jeu qui pendent : marche, arrêt, puis repos. Rien n'explose, rien n'entre dans une jambe, et l'arrêt
/// laisse le tissu où il pendait.
#[test]
#[ignore = "lit les archives du jeu"]
fn the_game_s_coats_swing_and_come_to_rest() {
    let vfs = VirtualFileSystem::mount(&default_data_path()).unwrap();
    let rig = Rig::load(&vfs).unwrap();
    let mut paths = vfs.find("armor\\");
    paths.retain(|p| p.ends_with(".nif"));
    paths.sort();
    let stand = rig.skeleton.to_world(&animation::local_pose(&rig.skeleton, &rig.idle, rig.idle.start));
    let straight = upright(&rig, &stand);
    assert!(straight > 0.99, "debout : {straight}");
    let shapes: Vec<(String, crate::formats::nif::NifSubMesh)> = paths.par_iter().flat_map_iter(|path| {
        let model = vfs.read(path).ok().and_then(|bytes| crate::formats::nif::parse(&bytes).ok());
        model.into_iter().flat_map(|model| model.submeshes).filter(|s| s.skin.is_some() && !s.dismember_cap).map(|s| (path.clone(), s))
    }).collect();
    let results: Vec<_> = shapes.par_iter().filter_map(|(path, sub)| {
        let pattern = Pattern::cut(&sub.positions, &sub.indices, sub.skin.as_ref()?)?;
        let mut cloth = Cloth::new();
        let mut body = Body { frame: NifTransform::identity(), wind: [0.0; 3], free: 1.0 };
        let dt = 1.0 / 60.0;
        for _ in 0..90 {
            cloth.step(&pattern, &rig, &stand, &body, dt);
        }
        let worst = |cloth: &Cloth| cloth.shift.iter().map(|&s| len(s)).fold(0.0, f32::max);
        let rest = worst(&cloth);
        let calm = cloth.shift.clone();
        for _ in 0..60 {
            body.frame.translation[1] += 120.0 * dt;
            cloth.step(&pattern, &rig, &stand, &body, dt);
        }
        let hem = (NODES - COLS..NODES).filter(|&n| pattern.live[n]).map(|n| cloth.shift[n][1] - calm[n][1]);
        let (lag, count) = hem.fold((0.0, 0.0), |(sum, n), y| (sum + y, n + 1.0));
        let moving = worst(&cloth);
        for _ in 0..240 {
            cloth.step(&pattern, &rig, &stand, &body, dt);
        }
        let after = cloth.shift.iter().zip(&calm).map(|(&a, &b)| len(super::sub(a, b))).fold(0.0, f32::max);
        Some((path.clone(), sub.name.clone(), rest, lag / f32::max(count, 1.0), moving, after))
    }).collect();
    for (path, name, rest, lag, moving, after) in &results {
        println!("repos {rest:5.1}  traîne {lag:6.2}  marche {moving:5.1}  retour {after:5.2}  {path} {name}");
    }
    println!("{} formes", results.len());
    assert!(results.len() > 120);
    // Une jupe étroite bute sur les jambes avant d'avoir traîné ; l'ensemble, lui, reste en arrière.
    let mean = results.iter().map(|r| r.3).sum::<f32>() / results.len() as f32;
    assert!(mean < -1.5, "traîne moyenne {mean}");
    for (path, name, rest, lag, moving, after) in results {
        assert!(rest < 12.0 && moving < 30.0 && after < 1.2, "{path} {name} : {rest} {moving} {after}");
        assert!(lag < 0.5, "{path} {name} part en avant : {lag}");
    }
}
