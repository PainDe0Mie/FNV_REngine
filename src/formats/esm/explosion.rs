//! Les explosions (`EXPL`) et les projectiles qui en portent une (`PROJ`).
//!
//! `EXPL.DATA` se lit sur `FragGrenadeExplosion` : force, dégâts, rayon, lumière, son, drapeaux, rayon
//! du voile sur l'image, matières, second son, puis les radiations qu'elle laisse : leur force, le temps
//! qu'elles mettent à se dissiper et leur rayon. Le jeu joue les deux sons ensemble — l'aigu et le grave
//! de la grenade sont deux fichiers.

use super::{f32_at, string_subrecord, subrecord, u32_at, EsmContents};

/// De quoi une explosion a l'air. Le jeu en a une quarantaine de modèles ; ce sont six familles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Look {
    /// Rien à voir : 31 explosions ne servent qu'à pousser, à blesser ou à faire du bruit.
    #[default]
    Unseen,
    Fire,
    /// Impulsion, Tesla, canon Gauss : un éclair bleu.
    Pulse,
    Plasma,
    /// Extincteur, fumigène, terre soulevée.
    Smoke,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Explosion {
    pub force: f32,
    pub damage: f32,
    pub radius: f32,
    /// Traverse les murs (0x10).
    pub through: bool,
    pub sounds: [u32; 2],
    /// L'effet d'image (`MNAM`), et jusqu'où il se voit.
    pub image: u32,
    pub image_radius: f32,
    pub look: Look,
    pub fallout: Option<Fallout>,
}

/// Les radiations que laisse une explosion : la mini-bombe, l'aura d'une goule luminescente.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Fallout {
    /// Par seconde, au centre.
    pub rads: f32,
    /// Le temps qu'elles mettent à disparaître, en secondes.
    pub lasts: f32,
    pub radius: f32,
}

/// Un projectile qui explose.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Charge {
    pub explosion: u32,
    /// Il rebondit et attend son heure, au lieu d'éclater au premier choc.
    pub lobbed: bool,
    /// Il attend le détonateur (0x400).
    pub remote: bool,
    pub gravity: f32,
    pub speed: f32,
    /// Une mine : à quelle distance un pas la réveille. Zéro pour une grenade.
    pub proximity: f32,
    /// La mèche d'une grenade, en secondes.
    pub fuse: f32,
    /// Le bip d'une mine qui s'est réveillée.
    pub warning: u32,
    pub model: String,
}

fn look(model: &str) -> Look {
    let model = model.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| model.contains(word));
    match () {
        _ if model.is_empty() || has(&["fxnull", "impactballistic", "fxgore"]) => Look::Unseen,
        _ if has(&["pulse", "tesla", "gauss", "laser", "geck"]) => Look::Pulse,
        _ if has(&["plasma", "glow", "plaser"]) => Look::Plasma,
        _ if has(&["extiquisher", "smoke", "shovel"]) => Look::Smoke,
        _ => Look::Fire,
    }
}

fn finite(value: f32) -> f32 {
    if value.is_finite() { value.max(0.0) } else { 0.0 }
}

pub(super) fn read(out: &mut EsmContents, form: u32, blast: bool, body: &[u8]) {
    let Some(data) = subrecord(body, b"DATA").filter(|d| d.len() >= 44) else { return };
    let model = string_subrecord(body, b"MODL").unwrap_or_default();
    let linked = |sig: &[u8; 4]| subrecord(body, sig).filter(|d| d.len() >= 4).map_or(0, |d| u32_at(d, 0));
    if blast {
        let explosion = Explosion {
            force: finite(f32_at(data, 0)),
            damage: finite(f32_at(data, 4)),
            radius: finite(f32_at(data, 8)),
            through: u32_at(data, 20) & 0x10 != 0,
            sounds: [u32_at(data, 16), u32_at(data, 32)],
            image: linked(b"MNAM"),
            image_radius: finite(f32_at(data, 24)),
            look: look(&model),
            fallout: (data.len() >= 48)
                .then(|| Fallout { rads: finite(f32_at(data, 36)), lasts: finite(f32_at(data, 40)), radius: finite(f32_at(data, 44)) })
                .filter(|f| f.rads > 0.0 && f.lasts > 0.0 && f.radius > 0.0),
        };
        out.explosions.insert(form, explosion);
        return;
    }
    // Sans le drapeau 0x2, l'explosion citée ne sert pas : lances et hachettes en portent une.
    let flags = u16::from_le_bytes([data[0], data[1]]);
    let explosion = u32_at(data, 36);
    if explosion == 0 || flags & 0x2 == 0 {
        return;
    }
    let charge = Charge {
        explosion,
        remote: flags & 0x400 != 0,
        lobbed: u16::from_le_bytes([data[2], data[3]]) == 2,
        gravity: finite(f32_at(data, 4)),
        speed: finite(f32_at(data, 8)),
        proximity: finite(f32_at(data, 28)),
        fuse: finite(f32_at(data, 32)),
        warning: u32_at(data, 40),
        model,
    };
    out.charges.insert(form, charge);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_tells_what_an_explosion_looks_like() {
        assert_eq!(look("Effects\\ExplosionGrenadeFrag.NIF"), Look::Fire);
        assert_eq!(look("Effects\\FXNullExplosionArt.NIF"), Look::Unseen);
        assert_eq!(look("Effects\\FXPulseExplosion01.NIF"), Look::Pulse);
        assert_eq!(look("Effects\\FXExplosionPlasma.NIF"), Look::Plasma);
        assert_eq!(look("Effects\\ExplosionFireExtiquisher01.NIF"), Look::Smoke);
        assert_eq!(look(""), Look::Unseen);
    }

    /// Les chiffres du plugin, et les fils entre armes, projectiles et explosions.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_grenades_and_mines_carry_their_explosion() {
        let esm = crate::formats::esm::load(&crate::vfs::installed_data().join("FalloutNV.esm")).unwrap();
        let named = |name: &str| esm.forms_by_name[&name.to_lowercase()];
        let grenade = &esm.charges[&named("GrenadeFragProjectile")];
        assert!(grenade.lobbed && grenade.proximity == 0.0 && grenade.fuse == 2.5, "{grenade:?}");
        let mine = &esm.charges[&named("MineFragProjectile")];
        assert!(mine.lobbed && mine.proximity == 100.0, "{mine:?}");
        assert!(!esm.charges[&named("MissileProjectile")].lobbed);
        assert!(esm.charges[&named("C4Projectile")].remote);
        assert!(!esm.charges.contains_key(&named("NVSpearProjectile")));
        for charge in esm.charges.values() {
            assert!(esm.explosions.contains_key(&charge.explosion), "{charge:?}");
        }
        let blast = &esm.explosions[&grenade.explosion];
        assert!(blast.damage > 0.0 && blast.radius > 100.0 && blast.look == Look::Fire, "{blast:?}");
        assert!(blast.sounds.iter().all(|&s| s != 0) && esm.image_effects.contains_key(&blast.image));
        let unseen = esm.explosions.values().filter(|e| e.look == Look::Unseen).count();
        println!("{} explosions dont {unseen} invisibles, {} projectiles explosifs", esm.explosions.len(), esm.charges.len());
    }
}
