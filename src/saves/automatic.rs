//! Un seul remplacement par sauvegarde. Le rang dans l'aperçu survit aux
//! redémarrages et ne dépend ni de l'horloge du jeu ni de celle du disque.
use super::*;

const COUNT: usize = 3;
// Les trois derniers noms ne servent que si un nom usuel est déjà occupé
// par autre chose (ancienne copie manuelle, fichier méconnaissable, lien…).
const NAMES: [&str; 6] = [
    AUTO, "Auto 2.reng", "Auto 3.reng", "Auto 4.reng", "Auto 5.reng", "Auto 6.reng",
];

pub(super) fn managed(path: &Path, info: &Info) -> bool {
    // Une ancienne Auto.reng et une partie manuelle nommée Auto.reng sont
    // indiscernables. Sans rang écrit par la rotation, les conserver toutes deux.
    info.auto.is_some_and(|rank| rank > 0) && NAMES.iter().any(|name| path.ends_with(name))
}

struct Slot {
    name: &'static str,
    previous: Option<Vec<u8>>,
    next: u64,
}

/// Un import FOS garde le même modèle à chaque porte. Toujours décoder l'état,
/// mais ne décompresser qu'une fois les blocs strictement identiques au premier
/// modèle vérifié. La copie ne survit pas à cette sauvegarde.
fn check_previous(data: &[u8], base: Option<&[u8]>, packed: &mut Option<Vec<u8>>) -> Result<()> {
    let (_, model) = native_parts(data)?;
    if !model.is_empty() && packed.as_deref() != Some(model) {
        let decoded = unpack_model(model)?;
        if packed.is_none() && model.len() <= 16 * 1024 * 1024 && decoded.as_deref() == base {
            *packed = Some(model.to_vec());
        }
    }
    Ok(())
}

fn choose(dir: &Path, base: Option<&[u8]>, packed: &mut Option<Vec<u8>>) -> Result<Slot> {
    let mut free = None;
    let mut oldest = None;
    let mut latest = 0u64;
    let mut count = 0;
    for name in NAMES {
        let path = dir.join(name);
        match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                free.get_or_insert(name);
                continue;
            }
            Err(e) => return Err(err(e)),
            Ok(m) if !m.is_file() || m.len() > MAX_FILE as u64 => continue,
            Ok(_) => {}
        }
        let data = bytes(&path)?;
        let Some(info) = preview_info(&data).filter(|info| managed(&path, info)) else { continue };
        count += 1;
        // Un aperçu intact ne garantit pas que l'état se décompresse et se recharge.
        let valid = check_previous(&data, base, packed).is_ok();
        let rank = (valid, info.auto.unwrap_or(0));
        latest = latest.max(rank.1);
        if oldest.as_ref().is_none_or(|(old, _, _)| rank < *old) {
            oldest = Some((rank, name, data));
        }
    }
    let next = latest.checked_add(1).ok_or("rang de sauvegarde épuisé")?;
    if count < COUNT && oldest.as_ref().is_none_or(|((valid, _), _, _)| *valid) {
        return Ok(Slot {
            name: free.ok_or("aucun emplacement automatique libre")?,
            previous: None,
            next,
        });
    }
    if count > COUNT {
        return Err("plus de trois sauvegardes automatiques, aucune remplacée".into());
    }
    let (_, name, previous) = oldest.ok_or("aucune sauvegarde automatique")?;
    Ok(Slot { name, previous: Some(previous), next })
}

pub(super) fn save(
    dir: &Path,
    state: &State,
    shot: &RgbImage,
    base: Option<&[u8]>,
    contents: &EsmContents,
) -> Result<&'static str> {
    fs::create_dir_all(dir).map_err(err)?;
    // Deux jeux lancés sur le même profil ne doivent pas choisir le même rang.
    // Le système libère le verrou même si le jeu s'arrête brutalement.
    let key = dir.join(".rengine-auto.lock");
    let lock = match OpenOptions::new().write(true).create_new(true).open(&key) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && key.symlink_metadata().is_ok_and(|m| m.is_file()) => {
            OpenOptions::new().write(true).open(key).map_err(err)?
        }
        Err(e) => return Err(err(e)),
    };
    lock.try_lock().map_err(err)?;

    let mut packed = None;
    let slot = choose(dir, base, &mut packed)?;
    let path = dir.join(slot.name);
    let data = native_numbered(state, shot, base, Some(slot.next), packed.as_deref())?;
    drop(packed);
    publish_checked(&path, &data, slot.previous.is_some(), |tmp| {
        verify(tmp, &data, base, contents)?;
        if let Some(old) = &slot.previous
            && (!path.symlink_metadata().map_err(err)?.is_file() || bytes(&path)? != *old)
        {
            return Err("sauvegarde modifiée pendant l'écriture".into());
        }
        Ok(())
    })?;
    println!("[Sauvegarde] {} octets dans {}", data.len(), path.display());
    Ok(slot.name)
}

pub(super) fn verify(tmp: &Path, data: &[u8], base: Option<&[u8]>, contents: &EsmContents) -> Result<()> {
    if !tmp.symlink_metadata().map_err(err)?.is_file() {
        return Err("fichier provisoire indisponible".into());
    }
    let disk = bytes(tmp)?;
    if disk != data {
        return Err("relecture de la sauvegarde différente de l'écriture".into());
    }
    let loaded = decode_native(&disk)?;
    if loaded.state.cell != 0 && !contents.interiors.contains_key(&loaded.state.cell) {
        return Err("cellule intérieure absente".into());
    }
    if loaded.base.as_deref() != base {
        return Err("modèle FOS différent après relecture".into());
    }
    Ok(())
}
