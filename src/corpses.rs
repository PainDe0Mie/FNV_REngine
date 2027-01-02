//! Les corps qui tombent : ce que la scène leur donne pour décor, et la force des coups qui les y
//! poussent. La chute elle-même est dans [`crate::game::ragdoll`], et son affichage dans
//! `render::world::corpse`.

use crate::formats::esm::{EsmContents, Standing};
use crate::game::ragdoll::Surroundings;
use crate::{App, Scene};

/// La force d'une arme, en unités par seconde données à un corps de 81 kilos — le poids de l'homme de
/// `skeleton.nif`. La « Kill Impulse » d'une arme n'a pas d'unité connue : avec ce facteur, un 9 mm
/// (4) fait partir le corps à 0,3 m/s, un fusil à pompe (25) à 1,8 et un fusil antimatériel (45) à
/// 3,2. C'est une approximation, réglée à l'œil.
const SPEED: f32 = 5.0;
const BODY: f32 = 81.0;
/// Ce qu'une arme sans force à elle en prend de moins : les valeurs de `fDeathForce…` sont celles d'un
/// coup de grâce, et un couteau (15 points, 28) projetterait plus loin qu'un fusil à pompe.
const PLAIN: f32 = 0.35;

/// La quantité de mouvement d'un coup de cette arme qui fait `damage` points.
fn momentum_of(contents: &EsmContents, weapon: u32, damage: f32) -> f32 {
    let force = contents.weapons.get(&weapon).map_or(0.0, |w| w.kill_impulse);
    let force = match force > 0.0 {
        true => force,
        false => {
            let set = |name: &str, default: f32| contents.setting(name, default);
            let (low, high) = (set("fDeathForceDamageMin", 0.1), set("fDeathForceDamageMax", 40.0));
            let share = ((damage - low) / (high - low).max(1e-3)).clamp(0.0, 1.0);
            let (least, most) = (set("fDeathForceForceMin", 20.0), set("fDeathForceForceMax", 60.0));
            (least + (most - least) * share) * PLAIN
        }
    };
    force * SPEED * BODY
}

/// La quantité de mouvement de ce coup, porté de `from` vers `to`.
pub(crate) fn push(contents: &EsmContents, weapon: u32, damage: f32, from: [f32; 3], to: [f32; 3]) -> [f32; 3] {
    let way: [f32; 3] = std::array::from_fn(|k| to[k] - from[k]);
    let length = way.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-6);
    let momentum = momentum_of(contents, weapon, damage);
    way.map(|v| v / length * momentum)
}

/// Les dégâts d'un coup qui ébranle quelqu'un autant que ça se peut : ceux d'un fusil de chasse.
pub(crate) const JOLTING: f32 = 40.0;

impl Scene {
    /// Le décor d'ici, pour ce qui y tombe.
    pub(crate) fn surroundings(&self) -> Surroundings<'_> {
        Surroundings { solid: self.solid(), ground: self.relief(), sill: self.sill() }
    }

    /// Fait tomber les morts d'ici, avant de les dessiner.
    pub(crate) fn tumble(&mut self, eye: [f32; 3], dt: f32) {
        let contents = self.contents.clone();
        let sill = self.sill();
        let (cast, around) = match self.here {
            0 => (self.cast.as_mut(), Surroundings { solid: &self.collision, ground: Some(&self.heights), sill }),
            cell => {
                let Some(mounted) = self.interiors.get_mut(&cell) else { return };
                (mounted.cast.as_mut(), Surroundings { solid: &mounted.collision, ground: mounted.relief.as_ref(), sill })
            }
        };
        let Some(cast) = cast else { return };
        let machine = &self.machine;
        let maimed: Vec<_> = machine
            .maimed()
            .filter_map(|(who, wounds)| {
                let body = contents.resolved_actor(machine.base_of(who))?.body_data;
                Some((who, wounds, contents.body_parts.get(&body)?.as_slice()))
            })
            .collect();
        cast.tumble(eye, dt, around, &contents.laid, &maimed);
        cast.feel(eye, around);
        // Là où un corps s'est arrêté, il reste : la partie qu'on sauve le retrouvera.
        for (form, position, yaw) in cast.take_rested() {
            self.machine.post(form, Standing { place: self.here, position, yaw });
        }
    }
}

impl App {
    /// Un coup de l'arme `weapon`, qui a fait `damage` points, touche `target` en `point` dans cette
    /// direction : s'il en meurt, c'est par là qu'il tombe. À appeler partout où des dégâts sont
    /// appliqués ; un vivant n'en garde rien.
    pub(crate) fn shove(&mut self, target: u32, point: [f32; 3], direction: [f32; 3], weapon: u32, damage: f32) {
        if damage <= 0.0 {
            return;
        }
        let from = std::array::from_fn(|k| point[k] - direction[k]);
        let push = push(&self.scene.contents, weapon, damage, from, point);
        if let Some((cast, seam)) = self.cast_by(target) {
            // De l'autre côté d'une porte ouverte, il est dans son repère.
            let (point, direction, push) = match seam {
                Some(seam) => (seam.carry(point), seam.outward(direction), seam.outward(push)),
                None => (point, direction, push),
            };
            cast.shove(target, point, push);
            cast.jolt(target, point, direction, damage / JOLTING);
        }
    }

    /// `PushActorAway` : quelqu'un, mort ou vif, est projeté loin de `from`. Les scripts demandent 5 pour une
    /// bourrade et 20 pour une explosion.
    pub(crate) fn thrust(&mut self, who: u32, from: [f32; 3], force: f32) {
        /// La vitesse que donne une force de un, en unités par seconde.
        const PER_FORCE: f32 = 45.0;
        let player = who == self.scene.machine.player_form();
        let at = match player {
            true => Some(self.player.feet),
            false => self.residents().iter().find(|(form, _)| *form == who).map(|(_, feet)| *feet),
        };
        let Some(at) = at else { return };
        let away = [at[0] - from[0], at[1] - from[1]];
        let far = away[0].hypot(away[1]).max(1.0);
        let speed = force.clamp(0.0, 40.0) * PER_FORCE;
        let velocity = [away[0] / far * speed, away[1] / far * speed, speed * 0.35];
        if player {
            self.player.throw(velocity);
        } else if let Some(cast) = self.scene.cast_here() {
            // La masse d'un homme, dans les unités des cadavres.
            cast.shove(who, [at[0], at[1], at[2] + 70.0], velocity.map(|v| v * BODY));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Les armes du plugin poussent dans l'ordre qu'on attend.
    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_weapons_push_according_to_their_size() {
        let contents = crate::formats::esm::load(&crate::vfs::installed_data().join("FalloutNV.esm")).unwrap();
        let find = |name: &str| contents.forms_by_name.get(&name.to_lowercase()).copied().unwrap_or_else(|| panic!("{name}"));
        let push = |name: &str| {
            let form = find(name);
            momentum_of(&contents, form, contents.weapons[&form].damage)
        };
        let (pistol, shotgun, rifle) = (push("WeapNV9mmPistol"), push("WeapNVHuntingShotgun"), push("WeapNVAntiMaterielRifle"));
        assert!(pistol < shotgun && shotgun < rifle, "{pistol} {shotgun} {rifle}");
        assert_eq!(contents.weapons[&find("WeapNVHuntingShotgun")].kill_impulse, 25.0);
        assert!(push("WeapKnife") < shotgun);
        assert!(contents.laid.len() > 350, "{} cadavres posés", contents.laid.len());
    }
}
