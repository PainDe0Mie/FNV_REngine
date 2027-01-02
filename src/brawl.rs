//! Le corps à corps au-delà du simple coup : le coup puissant et la parade.
//!
//! **Le coup puissant** part quand on tient le bouton d'attaque. Le jeu en a cinq par famille
//! d'armes, selon qu'on se tient sur place, qu'on avance, recule ou se décale : `1hmattackpower`,
//! `1hmattackforwardpower`… Le plugin donne à chacun son multiplicateur (`fDamagePowerAttack…Bonus` :
//! 3 sur place, 2 en mouvement).
//!
//! **La parade** se tient au clic droit, comme la visée avec une arme à feu. Elle retient une part
//! des coups portés de près et de face : `fBlockSkillBase` (5) plus `fBlockSkillMult` (0,3) par
//! point de compétence, en pour cent, sans dépasser `fBlockMax` (0,7). À 100 en Mêlée, 35 %.

use crate::App;
use crate::formats::esm::EsmContents;
use crate::game::vats::in_hand;

/// Le temps à tenir le bouton pour que le coup devienne puissant : `fPowerAttackDelay`, que le plugin
/// ne donne pas. 0,3 s est la valeur connue des jeux de la même famille.
const HOLD: f32 = 0.3;
/// Le temps de lever la garde : `Blend: 6` dans `1hmblockidle.kf`, à trente images par seconde.
pub(crate) const RAISING: f32 = 0.2;
/// La garde arrête ce qui vient de face, jusqu'à cet écart du regard, en degrés. Approximation : la
/// valeur de l'exécutable n'est pas dans le plugin.
const COVER: f32 = 75.0;
pub(crate) const MELEE: u32 = 38;
pub(crate) const UNARMED: u32 = 45;

/// Dans quel sens on se déplace quand le coup part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lunge {
    Standing,
    Forward,
    Back,
    Left,
    Right,
}

impl Lunge {
    pub const ALL: [Lunge; 5] = [Lunge::Standing, Lunge::Forward, Lunge::Back, Lunge::Left, Lunge::Right];

    /// Le stick suit l'axe dominant. À égalité, avancer ou reculer l'emporte comme au clavier.
    fn of(ahead: f32, right: f32) -> Lunge {
        if right.abs() > ahead.abs() {
            if right > 0.0 { Lunge::Right } else { Lunge::Left }
        } else if ahead > 0.0 {
            Lunge::Forward
        } else if ahead < 0.0 {
            Lunge::Back
        } else {
            Lunge::Standing
        }
    }

    /// Le nom de la séquence, après le préfixe de l'arme.
    pub fn stem(self) -> &'static str {
        match self {
            Lunge::Standing => "attackpower",
            Lunge::Forward => "attackforwardpower",
            Lunge::Back => "attackbackpower",
            Lunge::Left => "attackleftpower",
            Lunge::Right => "attackrightpower",
        }
    }

    pub(crate) fn bonus(self, data: &EsmContents) -> f32 {
        let (name, fallback) = match self {
            Lunge::Standing => ("fDamagePowerAttackStandBonus", 3.0),
            Lunge::Forward => ("fDamagePowerAttackForwardBonus", 2.0),
            Lunge::Back => ("fDamagePowerAttackBackBonus", 2.0),
            Lunge::Left | Lunge::Right => ("fDamagePowerAttackSideBonus", 2.0),
        };
        data.setting(name, fallback).max(1.0)
    }
}

/// Où en sont les bras du joueur.
#[derive(Debug, Default)]
pub(crate) struct Brawl {
    /// Depuis quand le bouton d'attaque est tenu, avant que le coup ne parte.
    charge: Option<f32>,
    /// Le multiplicateur du coup en route : 1 pour un coup ordinaire.
    force: Option<f32>,
    /// La garde, de baissée (0) à levée (1).
    pub(crate) guard: f32,
}

/// La part d'un coup que la garde retient.
pub(crate) fn held_back(data: &EsmContents, skill: f32) -> f32 {
    let percent = data.setting("fBlockSkillBase", 5.0) + data.setting("fBlockSkillMult", 0.3) * skill.clamp(0.0, 100.0);
    (percent / 100.0).clamp(0.0, data.setting("fBlockMax", 0.7))
}

/// `from` est devant quelqu'un qui se tient en `at` et regarde vers `forward`.
pub(crate) fn in_front(at: [f32; 3], forward: [f32; 3], from: [f32; 3]) -> bool {
    let to = [from[0] - at[0], from[1] - at[1]];
    let (far, gaze) = (to[0].hypot(to[1]), forward[0].hypot(forward[1]));
    far < 1.0 || gaze <= 0.0 || (to[0] * forward[0] + to[1] * forward[1]) / (far * gaze) >= COVER.to_radians().cos()
}

impl App {
    /// Le joueur a ses poings levés ou une arme de mêlée sortie.
    pub(crate) fn brawling(&self) -> bool {
        let machine = &self.scene.machine;
        machine.player().weapon_out && self.scene.contents.weapons.get(&in_hand(machine)).is_some_and(|w| w.anim_type <= 2)
    }

    /// Le bouton d'attaque s'enfonce. Rend `true` si on attend de savoir s'il sera tenu.
    pub(crate) fn wind_up(&mut self) -> bool {
        let automatic = self.scene.contents.weapons.get(&in_hand(&self.scene.machine)).is_some_and(|w| w.automatic);
        if !self.brawling() || automatic {
            return false;
        }
        self.brawl.charge = Some(0.0);
        true
    }

    /// Le bouton se relâche. Rend `true` si un coup ordinaire doit partir.
    pub(crate) fn unwind(&mut self) -> bool {
        self.brawl.charge.take().is_some()
    }

    pub(crate) fn drop_guard(&mut self) {
        self.brawl = Brawl::default();
    }

    /// Une image : le bouton tenu mûrit en coup puissant, et la garde se lève ou se baisse.
    pub(crate) fn tick_brawl(&mut self, dt: f32, controlled: bool, ahead: f32, right: f32) {
        if !controlled || !self.brawling() || self.seated.is_some() {
            self.brawl.charge = None;
            self.brawl.guard = 0.0;
        } else {
            let ready = !self.striking();
            if let Some(held) = self.brawl.charge {
                self.brawl.charge = Some(held + dt);
                if held + dt >= HOLD && ready {
                    // Le bouton toujours tenu, le suivant mûrit à son tour.
                    self.brawl.charge = Some(0.0);
                    self.power_blow(Lunge::of(ahead, right));
                }
            }
            // On ne pare pas en frappant.
            let goal = if (self.sights.held || self.pad.aiming()) && !self.striking() { 1.0 } else { 0.0 };
            self.brawl.guard += (goal - self.brawl.guard).clamp(-dt / RAISING, dt / RAISING);
        }
        self.viewmodel.guard(self.brawl.guard);
        self.avatar.guard(self.brawl.guard);
    }

    /// Porte un coup puissant.
    pub(crate) fn power_blow(&mut self, lunge: Lunge) {
        if !self.brawling() || self.striking() {
            return;
        }
        let bonus = lunge.bonus(&self.scene.contents);
        self.brawl.force = Some(bonus);
        println!("[Armes] Coup puissant ({lunge:?}), dégâts x{bonus}.");
        self.power_swing(lunge);
    }

    /// Ce que le coup qui arrive ajoute aux dégâts, une fois.
    pub(crate) fn spent_force(&mut self) -> f32 {
        self.brawl.force.take().unwrap_or(1.0)
    }

    /// Ce qui reste d'un coup de près porté depuis `from`, entre 0 et 1, une fois paré.
    pub(crate) fn parry(&mut self, from: [f32; 3]) -> f32 {
        let Some(forward) = self.renderer.as_ref().map(|r| r.camera().forward()) else { return 1.0 };
        // Le regard est celui d'ici, même quand le coup vient de l'autre côté d'une porte.
        let (feet, from) = (self.felt(self.player.feet), self.felt(from));
        if self.brawl.guard < 1.0 || !in_front(feet, forward, from) {
            return 1.0;
        }
        let form = in_hand(&self.scene.machine);
        let Some(weapon) = self.scene.contents.weapons.get(&form) else { return 1.0 };
        let (code, sound) = (if weapon.anim_type == 0 { UNARMED } else { MELEE }, weapon.sound_block);
        let skill = self.scene.machine.player().values.get(&code).copied().unwrap_or(0.0);
        let kept = held_back(&self.scene.contents, skill);
        self.audio.play_at(sound, feet);
        match self.third_person {
            true => {
                if let Some(vfs) = self.vfs.clone() {
                    self.avatar.recoil(&vfs, &self.scene.contents);
                }
            }
            false => self.viewmodel.recoil(),
        }
        println!("[Combat] Paré : {:.0} % du coup retenus.", kept * 100.0);
        1.0 - kept
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_keys_choose_the_blow() {
        assert_eq!(Lunge::of(0.0, 0.0), Lunge::Standing);
        assert_eq!(Lunge::of(1.0, 1.0), Lunge::Forward);
        assert_eq!(Lunge::of(-1.0, 0.0), Lunge::Back);
        assert_eq!(Lunge::of(0.0, -1.0), Lunge::Left);
    }

    #[test]
    fn a_slight_tilt_does_not_turn_a_side_blow_into_a_forward_or_back_blow() {
        assert_eq!(Lunge::of(0.1, -0.8), Lunge::Left);
        assert_eq!(Lunge::of(-0.1, 0.8), Lunge::Right);
        assert_eq!(Lunge::of(-0.8, 0.1), Lunge::Back);
        assert_eq!(Lunge::of(0.5, 0.5), Lunge::Forward);
    }

    #[test]
    fn skill_strengthens_the_guard_up_to_a_limit() {
        let data = EsmContents::default();
        assert!((held_back(&data, 0.0) - 0.05).abs() < 1e-6);
        assert!((held_back(&data, 100.0) - 0.35).abs() < 1e-6);
        assert_eq!(held_back(&data, 100.0), held_back(&data, 900.0));
    }

    #[test]
    fn the_guard_only_covers_the_front() {
        let (at, east) = ([0.0; 3], [1.0, 0.0, 0.0]);
        assert!(in_front(at, east, [50.0, 20.0, 0.0]));
        assert!(!in_front(at, east, [-50.0, 0.0, 0.0]));
        assert!(!in_front(at, east, [0.0, 50.0, 0.0]));
    }

    /// Chaque famille a ses cinq coups puissants et sa garde, de près comme de loin.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_stances_have_every_blow_and_a_guard() {
        use crate::game::animator::{self, Stance};
        use crate::render::world::Rig;
        let vfs = crate::vfs::VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let rig = Rig::first_person(&vfs).unwrap();
        for stance in [Stance::HandToHand, Stance::OneHandMelee, Stance::TwoHandMelee] {
            for lunge in Lunge::ALL {
                for folder in [animator::FIRST_PERSON, r"meshes\characters\_male"] {
                    let path = format!(r"{folder}\{}{}.kf", stance.prefix(), lunge.stem());
                    let clip = animator::read_clip(&vfs, &rig.skeleton, &path).unwrap_or_else(|| panic!("{path}"));
                    assert!(clip.hit() > 0.1 && clip.hit() < clip.animation.duration(), "{path} : {}", clip.hit());
                }
            }
            assert!(rig.moves.action(stance, animator::Action::Guard).is_some(), "{stance:?}");
            assert!(animator::read_clip(&vfs, &rig.skeleton, &animator::parried(animator::FIRST_PERSON, stance)).is_some());
        }
    }
}
