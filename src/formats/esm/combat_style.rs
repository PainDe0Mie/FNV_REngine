//! Les styles de combat (`CSTY`) : ce que fait quelqu'un entre deux coups.
//!
//! `FalloutNV.esm` en a 84, tous faits de `CSTD` (92 octets), `CSAD` (84) et `CSSD` (64). Un acteur
//! nomme le sien (`ZNAM`) ; les 1 860 qui n'en nomment pas prennent `DefaultCombatstyle`, comme les 515
//! qui le nomment. Les champs suivent les définitions de xEdit (`wbDefinitionsFNV`).

use super::{f32_at, subrecord, u32_at};

/// `DefaultCombatstyle`, celui de qui n'en a pas.
pub const DEFAULT: u32 = 0x3d;

/// Une durée tirée entre deux bornes, en secondes.
pub type Span = (f32, f32);

/// Les armes qu'il accepte de prendre (`CSSD`+40).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Allowed {
    #[default]
    Any,
    Melee,
    Ranged,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CombatStyle {
    /// La chance, sur cent, de se déplacer entre deux coups : 75 pour un homme, 20 pour un
    /// écorcheur, 0 pour un Protectron ou une tourelle.
    pub dodge: u8,
    /// Et si c'est le cas, celle de le faire de côté plutôt que d'avant en arrière.
    pub sideways: u8,
    /// Combien de temps dure un pas de côté, en avant, en arrière, et le repos entre deux.
    pub lateral: Span,
    pub forward: Span,
    pub back: Span,
    pub idle: Span,
    /// Jusqu'où il cherche à se couvrir, et la chance, sur cent, qu'il le fasse.
    pub cover_radius: f32,
    pub cover: f32,
    /// Combien de temps il reste à l'abri, puis combien de temps il en sort pour tirer.
    pub hide: Span,
    pub fire: Span,
    /// Ce qui multiplie la portée minimale et la portée maximale de son arme : 0,001 et 3 pour un
    /// tireur d'élite, 1 et 1 pour presque tous les autres.
    pub range: (f32, f32),
    pub allowed: Allowed,
    /// La chance, sur cent, de parer un coup, et d'en porter un puissant.
    pub block: u8,
    pub power: u8,
    /// Le poids de chaque coup puissant : sur place, en avant, en arrière, à gauche, à droite.
    pub lunges: [u8; 5],
    pub hold: Span,
    /// Pour fuir, il ne regarde que sa propre peau (`CSTD`+80, bit 2).
    pub personal: bool,
}

impl Default for CombatStyle {
    /// Les valeurs de `DefaultCombatstyle`.
    fn default() -> Self {
        CombatStyle {
            dodge: 75,
            sideways: 50,
            lateral: (0.5, 1.5),
            forward: (0.5, 1.0),
            back: (0.25, 0.75),
            idle: (0.5, 1.5),
            cover_radius: 2048.0,
            cover: 100.0,
            hide: (2.0, 2.0),
            fire: (2.0, 2.0),
            range: (1.0, 1.0),
            allowed: Allowed::Any,
            block: 30,
            power: 25,
            lunges: [20; 5],
            hold: (0.5, 1.5),
            personal: false,
        }
    }
}

impl CombatStyle {
    pub(super) fn read(body: &[u8]) -> Option<CombatStyle> {
        let standard = subrecord(body, b"CSTD").filter(|d| d.len() >= 36)?;
        let simple = subrecord(body, b"CSSD").filter(|d| d.len() >= 64)?;
        let span = |data: &[u8], at: usize| {
            let (low, high) = (f32_at(data, at), f32_at(data, at + 4));
            (low.max(0.0), high.max(low).max(0.0))
        };
        Some(CombatStyle {
            dodge: standard[0],
            sideways: standard[1],
            lateral: span(standard, 4),
            forward: span(standard, 12),
            back: span(standard, 20),
            idle: span(standard, 28),
            cover_radius: f32_at(simple, 0),
            cover: f32_at(simple, 4),
            hide: span(simple, 8),
            fire: span(simple, 24),
            range: (f32_at(simple, 32), f32_at(simple, 44)),
            allowed: match u32_at(simple, 40) {
                1 => Allowed::Melee,
                2 => Allowed::Ranged,
                _ => Allowed::Any,
            },
            block: standard.get(36).copied().unwrap_or(0),
            power: standard.get(52).copied().unwrap_or(0),
            lunges: std::array::from_fn(|i| standard.get(64 + i).copied().unwrap_or(0)),
            hold: if standard.len() >= 80 { span(standard, 72) } else { (0.0, 0.0) },
            personal: standard.get(80).is_some_and(|flags| flags & 4 != 0),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_styles_tell_a_sniper_from_a_deathclaw() {
        let esm = crate::formats::esm::load(&crate::vfs::installed_data().join("FalloutNV.esm")).unwrap();
        assert_eq!(esm.combat_styles.len(), 84);
        assert_eq!(esm.combat_styles[&DEFAULT], CombatStyle::default());
        let style = |name: &str| esm.combat_styles[&esm.forms_by_name[name]];
        let sniper = style("defaultsniperstyle");
        assert_eq!(sniper.range, (0.001, 3.0));
        assert_eq!(sniper.allowed, Allowed::Ranged);
        assert_eq!((style("csdeathclaw").dodge, style("csdeathclaw").lateral), (20, (0.25, 0.5)));
        assert_eq!(style("csprotectron").dodge, 0);
        let claws = style("csdeathclaw");
        assert_eq!((claws.block, claws.power, claws.lunges), (0, 50, [0, 40, 0, 30, 30]));
        // Un pillard du plugin nomme le sien.
        let raiders = esm.actors.values().filter(|a| a.combat_style == esm.forms_by_name["csraider"]).count();
        assert_eq!(raiders, 332);
    }
}
