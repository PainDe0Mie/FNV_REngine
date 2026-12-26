//! Les casinos (`CSNO`) : leurs règles, leur monnaie, et ce que leurs tables montrent.
//!
//! Les scripts des tables nomment un casino et deux mises ; tout le reste est ici. Un jeton (`CHIP`)
//! n'a pas de valeur écrite, le caissier l'échange à une capsule. Les billets (`CMNY`) sont des objets
//! ordinaires, que `parse_item` lit déjà avec leur valeur.

use super::{decode_string, f32_at, string_subrecord, subrecords, u32_at};

/// Un casino, tel que le plugin le décrit. Les chemins sont ceux du record, sans `meshes\` ni `textures\`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Casino {
    pub name: String,
    /// La part du sabot en dessous de laquelle le croupier mélange.
    pub shuffle: f32,
    /// Ce que rapporte un blackjack, pour une mise de un : 1,5 partout, 1,2 à l'Atomic Wrangler.
    pub blackjack_pays: f32,
    /// Combien d'arrêts chaque symbole occupe sur un rouleau. L'exécutable exige quatorze en tout.
    pub stops: [u32; 7],
    pub decks: u32,
    /// Les gains à partir desquels la maison ne veut plus du joueur.
    pub limit: i32,
    pub chip: u32,
    /// La quête dont le script distribue les cadeaux.
    pub quest: u32,
    /// Le croupier s'arrête à dix-sept même avec un as compté onze.
    pub stands_on_soft: bool,
    /// Les jetons du blackjack (1, 5, 10, 25, 100, spécial), puis celui de la roulette.
    pub chips: Vec<String>,
    pub slot_machine: String,
    pub blackjack_table: String,
    pub roulette_table: String,
    /// Les symboles des rouleaux, dans l'ordre de `stops`.
    pub symbols: Vec<String>,
    /// Le dos des cartes de chacun des paquets.
    pub backs: Vec<String>,
}

impl Casino {
    pub(super) fn read(body: &[u8]) -> Option<Self> {
        let mut casino = Self { name: string_subrecord(body, b"FULL").unwrap_or_default(), ..Self::default() };
        let mut known = false;
        for (sig, data) in subrecords(body) {
            match sig {
                b"DATA" if data.len() >= 56 => {
                    let int = |at: usize| u32_at(data, at);
                    casino.shuffle = f32_at(data, 0);
                    casino.blackjack_pays = f32_at(data, 4);
                    casino.stops = std::array::from_fn(|i| int(8 + 4 * i));
                    casino.decks = int(36);
                    casino.limit = int(40) as i32;
                    casino.chip = int(44);
                    casino.quest = int(48);
                    casino.stands_on_soft = int(52) & 1 != 0;
                    known = true;
                }
                b"MODL" => casino.chips.push(decode_string(data)),
                b"MOD2" => casino.slot_machine = decode_string(data),
                b"MOD3" => casino.blackjack_table = decode_string(data),
                b"MOD4" => casino.roulette_table = decode_string(data),
                b"ICON" => casino.symbols.push(decode_string(data)),
                b"ICO2" => casino.backs.push(decode_string(data)),
                _ => {}
            }
        }
        // Le huitième `MODL` répète la machine à sous.
        casino.chips.truncate(7);
        known.then_some(casino)
    }

    /// La texture d'une carte de ce casino : `suit` parmi `c`, `d`, `h`, `s`, `rank` de 1 à 13.
    pub fn face(&self, suit: char, rank: u8) -> Option<String> {
        let back = self.backs.first()?;
        let cut = back.to_ascii_lowercase().rfind("back.dds")?;
        Some(format!(r"textures\{}{suit}{rank:02}.dds", &back[..cut]))
    }

    pub fn back(&self) -> Option<String> {
        self.backs.first().map(|back| format!(r"textures\{back}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(sig: &[u8; 4], data: &[u8]) -> Vec<u8> {
        [sig.as_slice(), &(data.len() as u16).to_le_bytes(), data].concat()
    }

    #[test]
    fn a_casino_says_its_rules_and_its_cards() {
        let mut data = [0.35f32.to_le_bytes(), 1.2f32.to_le_bytes()].concat();
        for value in [2u32, 2, 2, 2, 2, 2, 2, 3, 5000, 0x144c3e, 0x161511, 1] {
            data.extend(value.to_le_bytes());
        }
        let body = [
            field(b"FULL", b"Atomic\0"),
            field(b"DATA", &data),
            field(b"MODL", b"a.nif\0"),
            field(b"ICO2", b"cards\\DeckB\\cardB_Back.dds\0"),
        ];
        let casino = Casino::read(&body.concat()).unwrap();
        assert_eq!((casino.blackjack_pays, casino.decks, casino.limit), (1.2, 3, 5000));
        assert_eq!((casino.chip, casino.quest, casino.stands_on_soft), (0x144c3e, 0x161511, true));
        assert_eq!(casino.face('h', 1).unwrap(), r"textures\cards\DeckB\cardB_h01.dds");
        assert!(Casino::read(&field(b"FULL", b"Vide\0")).is_none());
    }

    #[test]
    #[ignore = "nécessite les données Steam de Fallout New Vegas"]
    fn installed_casinos_have_a_chip_a_quest_and_all_their_pictures() {
        let data = crate::vfs::installed_data();
        let esm = super::super::load_order::LoadOrder::find(&data, crate::DEFAULT_ESM, true).load(None).unwrap();
        let vfs = crate::vfs::VirtualFileSystem::mount(data.clone()).unwrap();
        assert_eq!(esm.casinos.len(), 6);
        for casino in esm.casinos.values() {
            assert_eq!(casino.stops.iter().sum::<u32>(), 14, "{}", casino.name);
            assert_eq!((casino.chips.len(), casino.symbols.len()), (7, 7));
            assert!(esm.items.contains_key(&casino.chip) && esm.quests.contains_key(&casino.quest));
            for (suit, rank) in ['c', 'd', 'h', 's'].into_iter().flat_map(|s| (1..=13).map(move |r| (s, r))) {
                let face = casino.face(suit, rank).unwrap();
                assert!(vfs.read(&face).is_ok(), "{face}");
            }
            for model in [&casino.slot_machine, &casino.blackjack_table, &casino.roulette_table] {
                assert!(vfs.read(&format!(r"meshes\{model}")).is_ok(), "{model}");
            }
        }
        let limit = |name: &str| esm.casinos[&esm.forms_by_name[name]].limit;
        assert_eq!(limit("vikkivancecasinodata"), 2500);
        assert_eq!(limit("sierramadrecasinodata"), 10_000);
    }
}
