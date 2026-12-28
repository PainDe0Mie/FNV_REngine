//! Les textures de rechange d'un modèle (`MODS`, `MO2S`, `MO3S`).
//!
//! 532 modèles cités par `FalloutNV.esm` n'ont pas l'allure de leur fichier : le record nomme des
//! formes du modèle, et pour chacune un jeu de textures (`TXST`) qui remplace le sien. C'est ainsi que
//! la combinaison de l'Abri 21 et celle de l'Abri 101 sont un seul maillage, que les barbes d'une même
//! coupe diffèrent, et que 289 décors se déclinent.
//!
//! Le remplacement voyage dans le chemin du modèle, devant lui : `«forme|textures…»chemin`. Tout ce qui
//! range les modèles par chemin — lots, collisions, caches — distingue alors deux déclinaisons sans rien
//! savoir d'elles, et seule la lecture ([`crate::vfs::VirtualFileSystem::read_mesh`]) les habille.

/// Une forme du modèle, et les six textures qu'elle prend, dans l'ordre du NIF. Vide pour aucune.
#[derive(Debug, Clone, PartialEq)]
pub struct Swap {
    pub shape: String,
    pub textures: [String; 6],
}

/// Où va chaque image d'un `TXST` dans un NIF : diffuse, normales, masque des reflets, lueur, relief et
/// reflets d'un côté ; diffuse, normales, lueur, relief, reflets et masque de l'autre.
pub const SLOTS: [usize; 6] = [0, 1, 5, 2, 3, 4];

/// Le chemin de ce modèle habillé ainsi.
pub fn dressed(path: &str, swaps: &[Swap]) -> String {
    let heads: String = swaps.iter().map(|swap| format!("«{}|{}»", swap.shape, swap.textures.join("|"))).collect();
    heads + path
}

/// L'habit, et le chemin du fichier.
pub fn split(mut path: &str) -> (Vec<Swap>, &str) {
    let mut swaps = Vec::new();
    while let Some((head, rest)) = path.strip_prefix('«').and_then(|inner| inner.split_once('»')) {
        let mut parts = head.split('|').map(str::to_owned);
        let shape = parts.next().unwrap_or_default();
        swaps.push(Swap { shape, textures: std::array::from_fn(|_| parts.next().unwrap_or_default()) });
        path = rest;
    }
    (swaps, path)
}

/// Le fichier `bytes`, ses formes habillées de `swaps`. Rendu tel quel s'il ne se lit pas ainsi : les
/// visages (`.egt`, `.tri`) passent par le même chemin.
pub fn dress(bytes: Vec<u8>, swaps: &[Swap]) -> Vec<u8> {
    match swaps.is_empty() {
        true => bytes,
        false => rewrite(&bytes, swaps).unwrap_or(bytes),
    }
}

struct Cursor<'a>(&'a [u8], usize);

impl Cursor<'_> {
    fn skip(&mut self, count: usize) -> Option<()> {
        self.1 = self.1.checked_add(count).filter(|&at| at <= self.0.len())?;
        Some(())
    }
    fn u8(&mut self) -> Option<u8> {
        let value = *self.0.get(self.1)?;
        self.1 += 1;
        Some(value)
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes([self.u8()?, self.u8()?]))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from(self.u16()?) | u32::from(self.u16()?) << 16)
    }
    fn text(&mut self) -> Option<String> {
        let start = self.1 + 4;
        let length = self.u32()? as usize;
        self.skip(length)?;
        Some(self.0[start..self.1].iter().map(|&byte| char::from(byte)).collect())
    }
    /// L'en-tête commun d'un `NiObjectNET` : son nom, ses données en plus, son contrôleur.
    fn name(&mut self) -> Option<u32> {
        let name = self.u32()?;
        let extras = self.u32()? as usize;
        self.skip(extras.checked_mul(4)?)?;
        self.skip(4)?;
        Some(name)
    }
}

/// Un nouveau jeu de textures est ajouté à la fin pour chaque forme visée, au lieu de récrire le sien :
/// d'autres formes du fichier peuvent le partager.
fn rewrite(bytes: &[u8], swaps: &[Swap]) -> Option<Vec<u8>> {
    let head = bytes.iter().take(128).position(|&byte| byte == b'\n')? + 1;
    let mut at = Cursor(bytes, head);
    if at.u32()? != 0x1402_0007 {
        return None;
    }
    at.skip(5)?;
    let count_at = at.1;
    let count = at.u32()? as usize;
    at.skip(4)?;
    for _ in 0..3 {
        let length = at.u8()?;
        at.skip(usize::from(length))?;
    }
    let kinds: Vec<String> = (0..at.u16()?).map(|_| at.text()).collect::<Option<_>>()?;
    let set_kind = kinds.iter().position(|kind| kind == "BSShaderTextureSet")? as u16;
    let ranks: Vec<u16> = (0..count).map(|_| at.u16()).collect::<Option<_>>()?;
    let ranks_end = at.1;
    let sizes: Vec<usize> = (0..count).map(|_| at.u32().map(|size| size as usize)).collect::<Option<_>>()?;
    let sizes_end = at.1;
    let names = at.u32()?;
    at.skip(4)?;
    let names: Vec<String> = (0..names).map(|_| at.text()).collect::<Option<_>>()?;
    let groups = at.u32()? as usize;
    at.skip(groups.checked_mul(4)?)?;
    let first = at.1;
    let mut starts = Vec::with_capacity(count);
    for size in &sizes {
        starts.push(at.1);
        at.skip(*size)?;
    }
    let end = at.1;
    let kind = |block: usize| kinds.get(usize::from(ranks[block] & 0x7FFF)).map_or("", String::as_str);

    let mut blocks = bytes[first..end].to_vec();
    let mut added: Vec<Vec<u8>> = Vec::new();
    for block in (0..count).filter(|&block| matches!(kind(block), "NiTriShape" | "NiTriStrips" | "BSSegmentedTriShape")) {
        let mut at = Cursor(bytes, starts[block]);
        let name = names.get(at.name()? as usize);
        let Some(swap) = name.and_then(|name| swaps.iter().find(|swap| swap.shape.eq_ignore_ascii_case(name))) else { continue };
        // Drapeaux, place, rotation et échelle.
        at.skip(4 + 12 + 36 + 4)?;
        for _ in 0..at.u32()? {
            let property = at.u32()? as usize;
            if property >= count || kind(property) != "BSShaderPPLightingProperty" {
                continue;
            }
            let mut shader = Cursor(bytes, starts[property]);
            shader.name()?;
            // Drapeaux, sorte, deux mots d'options, force des reflets et répétition.
            shader.skip(2 + 4 + 4 + 4 + 4 + 4)?;
            let link = shader.1 - first;
            blocks.get_mut(link..link + 4)?.copy_from_slice(&((count + added.len()) as u32).to_le_bytes());
            let mut set = 6u32.to_le_bytes().to_vec();
            for texture in &swap.textures {
                let text: Vec<u8> = texture.chars().map(|letter| u8::try_from(letter).unwrap_or(b'?')).collect();
                set.extend((text.len() as u32).to_le_bytes());
                set.extend(text);
            }
            added.push(set);
        }
    }

    let mut out = bytes[..ranks_end].to_vec();
    out[count_at..count_at + 4].copy_from_slice(&((count + added.len()) as u32).to_le_bytes());
    added.iter().for_each(|_| out.extend(set_kind.to_le_bytes()));
    out.extend(&bytes[ranks_end..sizes_end]);
    added.iter().for_each(|set| out.extend((set.len() as u32).to_le_bytes()));
    out.extend(&bytes[sizes_end..first]);
    out.extend(blocks);
    added.iter().for_each(|set| out.extend(set));
    out.extend(&bytes[end..]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_outfit_travels_in_the_path_and_comes_back() {
        let swap = Swap { shape: "Barbe:0".into(), textures: ["a.dds", "a_n.dds", "", "", "", ""].map(String::from) };
        let path = dressed(r"tetes\barbe.nif", &[swap.clone(), swap.clone()]);
        assert_eq!(split(&path), (vec![swap.clone(), swap.clone()], r"tetes\barbe.nif"));
        assert_eq!(path.rsplit('\\').next(), Some("barbe.nif"));
        assert_eq!(split("porte.nif"), (Vec::new(), "porte.nif"));
        assert_eq!(dress(b"FREGT003".to_vec(), &[swap]), b"FREGT003");
    }

    #[test]
    #[ignore = "lit les archives du jeu"]
    fn installed_vault_21_wears_its_own_number() {
        let vfs = crate::vfs::VirtualFileSystem::mount(crate::vfs::installed_data()).unwrap();
        let esm = crate::formats::esm::load(&crate::vfs::installed_data().join("FalloutNV.esm")).unwrap();
        let suit = &esm.armors[&esm.forms_by_name["vaultsuit21"]];
        let pictures = |path: &str| -> Vec<String> {
            let model = super::super::parse(&vfs.read_mesh(path).unwrap()).unwrap();
            model.submeshes.iter().filter_map(|sub| sub.material.diffuse.as_ref()).map(|path| path.to_ascii_lowercase()).collect()
        };
        for female in [false, true] {
            let path = suit.model(female).unwrap();
            let (own, plain) = (pictures(path), pictures(split(path).1));
            assert_eq!(own.len(), plain.len());
            assert!(own.iter().any(|p| p.contains("21")) && !plain.iter().any(|p| p.contains("21")), "{own:?} {plain:?}");
        }
        // Et tout ce que le jeu habille se lit encore, avec autant de formes.
        let mut dressed = 0;
        for base in esm.base_objects.values().filter(|base| base.model.starts_with('«')) {
            let (swaps, file) = split(&base.model);
            let Ok(raw) = vfs.read_mesh(file) else { continue };
            let read = |bytes: &[u8]| super::super::parse(bytes).map(|model| model.submeshes.len());
            let worn = dress(raw.clone(), &swaps);
            assert_eq!(read(&worn).ok(), read(&raw).ok(), "{}", base.model);
            dressed += usize::from(worn != raw);
        }
        println!("{dressed} objets habillés");
        assert!(dressed > 300, "{dressed}");
    }
}
