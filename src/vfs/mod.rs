//! Système de fichiers virtuel : présente le dossier `Data\` de Fallout New Vegas comme un
//! seul arbre de fichiers, en fusionnant les archives .bsa et les fichiers "libres" (posés
//! directement sur le disque par les mods).
//!
//! Règles de priorité, calquées sur celles du vrai moteur :
//!   1. un fichier libre dans `Data\` gagne toujours sur le même chemin dans une archive ;
//!   2. entre archives, la dernière chargée gagne — donc les DLC écrasent `Update.bsa`,
//!      qui écrase les archives de base ;
//!   3. un pack du joueur gagne sur tout le reste. Voir [`packs`].
//!
//! C'est ce qui manquait le plus dans la version précédente : elle ne montait que
//! `Fallout - Meshes.bsa` et les deux archives de textures, en ignorant `Update.bsa` (qui
//! contient les correctifs d'assets officiels) et tous les DLC.

pub mod bsa;
mod packs;

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, PoisonError, RwLock, RwLockReadGuard};
use std::time::Instant;

use bsa::{normalize_path, BsaArchive};

use crate::formats::nif::swaps;

/// Ordre de chargement des archives du jeu de base, tel que listé par `SArchiveList` dans
/// `Fallout_default.ini`. Les archives absentes sont simplement ignorées.
const BASE_ARCHIVES: &[&str] = &[
    "Fallout - Meshes.bsa",
    "Fallout - Misc.bsa",
    "Fallout - Sound.bsa",
    "Fallout - Voices1.bsa",
    "Fallout - Textures.bsa",
    "Fallout - Textures2.bsa",
    "Update.bsa",
];

/// Ordre de chargement des DLC officiels (celui du gestionnaire de modules du jeu).
const DLC_ARCHIVES: &[&str] = &[
    "DeadMoney - Main.bsa",
    "DeadMoney - Sounds.bsa",
    "HonestHearts - Main.bsa",
    "HonestHearts - Sounds.bsa",
    "OldWorldBlues - Main.bsa",
    "OldWorldBlues - Sounds.bsa",
    "LonesomeRoad - Main.bsa",
    "LonesomeRoad - Sounds.bsa",
    "GunRunnersArsenal - Main.bsa",
    "GunRunnersArsenal - Sounds.bsa",
    "ClassicPack - Main.bsa",
    "MercenaryPack - Main.bsa",
    "TribalPack - Main.bsa",
    "CaravanPack - Main.bsa",
];

#[derive(Debug)]
pub enum VfsError {
    /// Le dossier `Data\` n'existe pas ou ne contient aucune archive lisible.
    NotMounted(String),
    /// Le chemin demandé n'existe ni en fichier libre ni dans aucune archive montée.
    NotFound(String),
    /// Le fichier existe mais n'a pas pu être lu / décompressé.
    Io(String, std::io::Error),
}

impl std::fmt::Display for VfsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VfsError::NotMounted(m) => write!(f, "VFS non monté : {m}"),
            VfsError::NotFound(p) => write!(f, "introuvable : {p}"),
            VfsError::Io(p, e) => write!(f, "lecture de '{p}' impossible : {e}"),
        }
    }
}

impl std::error::Error for VfsError {}

/// Les plugins et le fichier de réglages se lisent hors de l'index des fichiers
/// libres. Une copie de l'installation peut avoir changé la casse de leur nom.
pub(crate) fn open_disk_file(path: &Path) -> io::Result<File> {
    with_disk_file(path, |p| File::open(p))
}

/// La découverte des DLC et de leurs maîtres doit suivre les mêmes règles que l'ouverture.
pub(crate) fn is_disk_file(path: &Path) -> bool {
    with_disk_file(path, Path::metadata).is_ok_and(|m| m.is_file())
}

fn with_disk_file<T>(path: &Path, read: impl Fn(&Path) -> io::Result<T>) -> io::Result<T> {
    // Ne parcourir le dossier que si le nom exact manque. Une erreur de permission
    // sur le fichier demandé ne doit pas faire charger une autre variante.
    let missing = match read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => e,
        result => return result,
    };
    let Some(name) = path.file_name() else { return Err(missing) };
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));

    // Comme pour les BSA, départager les variantes par ordre lexical.
    let actual = std::fs::read_dir(dir)?
        .flatten()
        .filter(|e| e.file_name().eq_ignore_ascii_case(name))
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .min();
    read(&actual.ok_or(missing)?)
}

#[cfg_attr(test, derive(Default))]
pub struct VirtualFileSystem {
    /// Archives montées, **de la plus prioritaire à la moins prioritaire** : la recherche
    /// s'arrête au premier hit, ce qui donne gratuitement la sémantique « le dernier chargé
    /// gagne » une fois la liste inversée au montage.
    archives: Vec<BsaArchive>,
    /// Index des fichiers libres de `Data\` (chemin normalisé -> chemin disque réel). Construit
    /// une seule fois au montage : tester l'existence sur disque à chaque `read()` coûterait un
    /// appel système par tentative, sur des dizaines de milliers de tentatives au chargement.
    loose_files: HashMap<String, PathBuf>,
    /// Les fichiers des packs, à part : un pack peut s'installer en pleine partie.
    packs: RwLock<HashMap<String, PathBuf>>,
    /// Les séquences d'attaque possibles, au premier coup de mêlée qui les demande.
    attacks: OnceLock<Vec<String>>,
    /// Position des silhouettes lointaines déjà lues dans les archives de ce montage.
    lod_centers: RwLock<HashMap<String, [f32; 2]>>,
    /// Dossier `Data\` monté. Sert à retrouver les fichiers qui vivent à côté des archives sans
    /// être indexés comme des ressources : les `.ini` de réglages, à la racine de l'installation.
    data_path: PathBuf,
}

/// Les tests sur une installation doivent tous lire le même jeu, y compris
/// ceux qui n'ont besoin que du plugin ou de la vidéo d'introduction.
#[cfg(test)]
pub(crate) fn installed_data() -> PathBuf {
    std::env::var_os("FNV_DATA").map(PathBuf::from).unwrap_or_else(default_data_path)
}

/// Emplacement Steam lorsque le joueur n'a pas indiqué de chemin.
pub(crate) fn default_data_path() -> PathBuf {
    #[cfg(target_os = "linux")]
    if let Some(home) = std::env::home_dir().filter(|p| p.is_absolute()) {
        let xdg = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
        return steam_data(&home, xdg.as_deref());
    }
    let steam = Path::new("C:/Program Files (x86)/Steam");
    steam_game(std::iter::once(steam)).unwrap_or_else(|| steam.join(GAME).join("Data"))
}

const GAME: &str = "steamapps/common/Fallout New Vegas";

/// Certaines bibliothèques copiées sous Linux portent encore le nom SteamApps.
/// Suivre d'abord le chemin officiel. Une variante vide ne doit pas cacher la suivante.
fn in_steam(dir: &Path, path: &str, find: &mut dyn FnMut(&Path) -> Option<PathBuf>) -> Option<PathBuf> {
    if path.is_empty() {
        return find(dir);
    }
    let (name, rest) = path.split_once('/').unwrap_or((path, ""));
    if let Some(found) = in_steam(&dir.join(name), rest, find) {
        return Some(found);
    }
    let mut others: Vec<_> = dir.read_dir().ok()?
        .flatten()
        .filter(|e| e.file_name() != name && e.file_name().eq_ignore_ascii_case(name))
        .map(|e| e.path())
        .collect();
    others.sort_unstable();
    others.iter().find_map(|other| in_steam(other, rest, find))
}

/// Chercher d'abord dans les dossiers connus, puis sur les autres disques.
/// Une copie du seul plugin reste un repli pour les lectures sans archives.
fn steam_game<'a>(mut roots: impl Iterator<Item = &'a Path> + Clone) -> Option<PathBuf> {
    let mut partial = None;
    let mut game = |root: &Path| {
        in_steam(root, &format!("{GAME}/Data"), &mut |data| {
            if !is_disk_file(&data.join(crate::DEFAULT_ESM)) {
                return None;
            }
            // Sans la moindre archive, le montage échouerait à coup sûr.
            if let Ok(files) = data.read_dir()
                && !files.flatten().any(|e| {
                    let p = e.path();
                    p.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("bsa")) && p.is_file()
                })
            {
                partial.get_or_insert_with(|| data.to_owned());
                return None;
            }
            Some(data.to_owned())
        })
    };
    roots.clone().find_map(&mut game)
        .or_else(|| roots.find_map(|steam| secondary_game(steam, &mut game)))
        .or(partial)
}

/// Steam écrit une paire par ligne. Dans l'ancien format la clé est le
/// numéro de la bibliothèque. Dans le nouveau, le champ « path » du bloc.
fn library_path(line: &str) -> Option<PathBuf> {
    let (key, rest) = line.trim_start().strip_prefix('"')?.split_once('"')?;
    if key != "path" && key.parse::<u32>().is_err() {
        return None;
    }
    let value = rest.trim().strip_prefix('"')?.strip_suffix('"')?;
    let dir = PathBuf::from(value.replace("\\\\", "\\").replace("\\\"", "\""));
    // Les tailles des jeux dans le bloc « apps » ont aussi des clés numériques.
    dir.is_absolute().then_some(dir)
}

fn secondary_game(steam: &Path, game: &mut dyn FnMut(&Path) -> Option<PathBuf>) -> Option<PathBuf> {
    use std::io::{BufRead, BufReader};

    // La liste peut exister sans qu'aucune de ses installations ne soit complète.
    in_steam(steam, "steamapps", &mut |dir| {
        let file = open_disk_file(&dir.join("libraryfolders.vdf")).ok()?;
        // Un libellé dans un autre encodage ne doit pas cacher les disques suivants.
        BufReader::new(file).split(b'\n').map_while(Result::ok)
            .filter_map(|s| library_path(std::str::from_utf8(&s).ok()?))
            .find_map(|root| game(&root))
    })
}

#[cfg(target_os = "linux")]
fn steam_data(home: &Path, xdg: Option<&Path>) -> PathBuf {
    let local = home.join(".local/share/Steam");
    let roots = [
        xdg.filter(|p| p.is_absolute()).map(|p| p.join("Steam")),
        Some(home.join(".steam/steam")),
        Some(local.clone()),
        Some(home.join(".steam/root")),
        Some(home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam")),
        Some(home.join(".var/app/com.valvesoftware.Steam/data/Steam")),
    ];
    steam_game(roots.iter().filter_map(Option::as_deref))
        .unwrap_or_else(|| local.join(GAME).join("Data"))
}

impl VirtualFileSystem {
    /// Monte le dossier `Data\` : indexe les fichiers libres puis ouvre toutes les archives
    /// trouvées. Échoue seulement si aucune archive n'a pu être montée — un dossier valide
    /// mais partiel (installation en cours de téléchargement, par ex.) donne un VFS utilisable.
    #[cfg(test)]
    pub fn mount(data_path: impl AsRef<Path>) -> Result<Self, VfsError> {
        Self::mount_with(data_path, true, None)
    }

    /// [`Self::mount`], sans les archives des DLC si `dlc` est faux, et avec les packs rangés dans `packs`.
    pub fn mount_with(data_path: impl AsRef<Path>, dlc: bool, packs: Option<&Path>) -> Result<Self, VfsError> {
        let t0 = Instant::now();
        let data_path = data_path.as_ref().to_path_buf();

        if !data_path.is_dir() {
            return Err(VfsError::NotMounted(format!("{} n'est pas un dossier", data_path.display())));
        }

        println!("[VFS] Montage de {}", data_path.display());

        let loose_files = index_loose_files(&data_path);
        if !loose_files.is_empty() {
            println!("[VFS] {} fichier(s) libre(s) indexé(s) (prioritaires sur les archives).", loose_files.len());
        }

        // Ordre de chargement : base -> DLC -> archives inconnues (mods), puis inversion pour
        // que la recherche parte du plus prioritaire.
        let mut extra: Vec<String> = std::fs::read_dir(&data_path)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let is_bsa = Path::new(&name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("bsa"));
                (is_bsa && e.path().is_file()).then_some(name)
            })
            .collect();
        extra.sort();

        // Retirer les variantes officielles de la liste des mods. Le nom exact gagne,
        // sinon le premier dans l'ordre trié. Si la lecture du dossier échoue, tenter
        // le nom usuel.
        let mut load_order = Vec::new();
        for &official in BASE_ARCHIVES.iter().chain(DLC_ARCHIVES) {
            let actual = extra
                .extract_if(.., |name| name.eq_ignore_ascii_case(official))
                .min_by_key(|name| name != official);
            load_order.push(actual.unwrap_or_else(|| official.to_owned()));
        }
        if !dlc {
            load_order.truncate(BASE_ARCHIVES.len());
        }
        if !extra.is_empty() {
            println!("[VFS] {} archive(s) hors liste officielle détectée(s) (mods) : {}", extra.len(), extra.join(", "));
        }
        load_order.extend(extra);

        let mut archives = Vec::new();
        for file_name in &load_order {
            let path = data_path.join(file_name);
            if !path.is_file() {
                continue;
            }
            match BsaArchive::open(&path) {
                Ok(archive) => {
                    println!(
                        "[VFS]   + {} ({} dossiers, {} fichiers)",
                        archive.name, archive.folder_count, archive.file_count
                    );
                    archives.push(archive);
                }
                Err(e) => eprintln!("[VFS]   ! {file_name} ignorée : {e}"),
            }
        }

        if archives.is_empty() {
            return Err(VfsError::NotMounted(format!(
                "aucune archive .bsa lisible dans {}",
                data_path.display()
            )));
        }

        // Le dernier chargé doit gagner -> on cherche dans l'ordre inverse du chargement.
        archives.reverse();

        let total_files: u32 = archives.iter().map(|a| a.file_count).sum();
        println!(
            "[VFS] {} archive(s) montée(s), {} fichiers indexés en {:.2?}.",
            archives.len(),
            total_files,
            t0.elapsed()
        );

        let packs = RwLock::new(packs.map(packs::index).unwrap_or_default());
        Ok(Self { archives, loose_files, packs, data_path, attacks: OnceLock::new(), lod_centers: RwLock::default() })
    }

    /// Relit les packs de `dir`. Ce qui est déjà chargé ne change pas : c'est à qui l'affiche de le relire.
    pub fn mount_packs(&self, dir: &Path) {
        let found = packs::index(dir);
        *self.packs.write().unwrap_or_else(PoisonError::into_inner) = found;
    }

    fn packs(&self) -> RwLockReadGuard<'_, HashMap<String, PathBuf>> {
        self.packs.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lit un fichier du VFS. `path` est un chemin relatif à `Data\`, avec ou sans préfixe de
    /// dossier, en `/` ou `\`, dans n'importe quelle casse (ex: `meshes/architecture/porte.nif`).
    pub fn read(&self, path: &str) -> Result<Vec<u8>, VfsError> {
        let key = normalize_path(path);

        let pack = self.packs().get(&key).cloned();
        if let Some(disk_path) = pack.as_ref().or_else(|| self.loose_files.get(&key)) {
            return std::fs::read(disk_path).map_err(|e| VfsError::Io(path.to_string(), e));
        }

        for archive in &self.archives {
            if archive.contains(&key) {
                return archive.extract(&key).map_err(|e| VfsError::Io(path.to_string(), e));
            }
        }

        Err(VfsError::NotFound(path.to_string()))
    }

    /// `true` si le chemin existe (sans le lire ni le décompresser).
    /// Le dossier `Data\` monté. La racine de l'installation, où vivent les `.ini`, en est le
    /// parent.
    pub fn data_path(&self) -> &Path {
        &self.data_path
    }

    pub fn exists(&self, path: &str) -> bool {
        let key = normalize_path(path);
        self.packs().contains_key(&key) || self.loose_files.contains_key(&key) || self.archives.iter().any(|a| a.contains(&key))
    }

    /// Lit un maillage. Les chemins `MODL` des ESM sont relatifs au dossier `Meshes\`
    /// (ex: `architecture\porte.nif`) alors que les archives les indexent avec ce dossier
    /// inclus : on essaie donc les deux formes.
    pub fn read_mesh(&self, model_path: &str) -> Result<Vec<u8>, VfsError> {
        let (swaps, path) = swaps::split(model_path);
        Ok(swaps::dress(self.read(&self.asset_key(path, "meshes"))?, &swaps))
    }

    /// Même recherche que `read_mesh`, sans lire ni décompresser le modèle.
    pub(crate) fn mesh_exists(&self, model_path: &str) -> bool {
        self.exists(&self.asset_key(swaps::split(model_path).1, "meshes"))
    }

    /// Un chemin déjà normalisé par find. Le centre d'un bloc d'archive reste
    /// valable pour ce montage, même en changeant de quartier. Les fichiers
    /// libres et les packs sont modifiables, il faut les relire à chaque fois.
    /// Le booléen demande de retenir le centre après lecture d'un nouveau bloc.
    pub(crate) fn read_lod(&self, key: &str, visible: impl FnOnce([f32; 2]) -> bool) -> Option<(Vec<u8>, bool)> {
        if !key.starts_with("meshes\\") || self.loose_files.contains_key(key) || self.packs().contains_key(key) {
            return Some((self.read_mesh(key).ok()?, false));
        }
        let center = self.lod_centers.read().unwrap_or_else(PoisonError::into_inner).get(key).copied();
        if center.is_some_and(|xy| !visible(xy)) {
            return None;
        }
        // Lire cette archive même si un pack arrive entre la recherche et la décompression.
        let archive = self.archives.iter().find(|a| a.contains(key))?;
        Some((archive.extract(key).ok()?, center.is_none()))
    }

    pub(crate) fn remember_lod(&self, key: &str, center: [f32; 2]) {
        self.lod_centers.write().unwrap_or_else(PoisonError::into_inner).insert(key.to_owned(), center);
    }

    /// Lit une texture. Les chemins stockés dans les NIF incluent en général déjà `textures\`,
    /// mais pas toujours (certains meshes de mods, et les chemins qu'on fabrique nous-mêmes).
    pub fn read_texture(&self, texture_path: &str) -> Result<Vec<u8>, VfsError> {
        self.read(&self.asset_key(texture_path, "textures"))
    }

    fn asset_key(&self, path: &str, prefix: &str) -> String {
        let mut key = normalize_path(path);
        // Quelques NIF stockent un chemin absolu depuis la racine du jeu (`Data\Textures\...`)
        // au lieu d'un chemin relatif au dossier `Data\`. Les archives, elles, n'indexent
        // jamais ce préfixe.
        if let Some(stripped) = key.strip_prefix("data\\") {
            key = stripped.to_string();
        }
        if key.starts_with(&format!("{prefix}\\")) {
            return key;
        }
        // Chemin sans son dossier racine : on tente d'abord la forme préfixée (le cas courant),
        // puis la forme brute, au cas où l'archive stockerait vraiment le fichier à la racine.
        let prefixed = format!("{prefix}\\{key}");
        if self.exists(&prefixed) { prefixed } else { key }
    }

    /// Range par dossier tous les fichiers situés sous l'un des `prefixes`.
    ///
    /// Un seul parcours des 180 869 chemins montés, fait une fois, plutôt qu'une recherche par
    /// sous-chaîne à chaque déclenchement : plus de la moitié des sons du plugin ne nomment pas un
    /// fichier mais un **dossier de variantes**, dans lequel il faut tirer au sort à chaque pas.
    /// Refaire la recherche à chaque fois coûterait un balayage complet des archives deux fois par
    /// seconde de marche.
    ///
    /// Les clés et les valeurs sont des chemins normalisés, prêts pour [`Self::read`].
    pub fn folder_index(&self, prefixes: &[&str]) -> HashMap<String, Vec<String>> {
        let prefixes: Vec<String> = prefixes.iter().map(|p| normalize_path(p)).collect();
        let mut out: HashMap<String, Vec<String>> = HashMap::new();

        let mut add = |path: &str| {
            if !prefixes.iter().any(|p| path.starts_with(p.as_str())) {
                return;
            }
            let Some(cut) = path.rfind('\\') else { return };
            out.entry(path[..=cut].to_string()).or_default().push(path.to_string());
        };

        for path in self.packs().keys().chain(self.loose_files.keys()) {
            add(path);
        }
        for archive in &self.archives {
            for path in archive.paths() {
                add(path);
            }
        }

        // Une même variante peut vivre dans deux archives ; l'ordre stable, lui, est ce qui rend
        // le tirage reproductible d'une exécution à l'autre.
        for files in out.values_mut() {
            files.sort();
            files.dedup();
        }
        out
    }

    /// Les coups de mêlée ont des suffixes libres. Ne parcourir toutes les archives
    /// qu'une fois, en gardant l'ordre de `find` et un seul nom par variante.
    pub(crate) fn attack_files(&self) -> &[String] {
        self.attacks.get_or_init(|| {
            let packs = self.packs();
            let mut files: Vec<_> = packs.keys().chain(self.loose_files.keys()).map(String::as_str)
                .chain(self.archives.iter().flat_map(BsaArchive::paths))
                .filter(|path| path.ends_with(".kf") && path.contains("attack"))
                .map(str::to_owned)
                .collect();
            files.sort_unstable();
            files.dedup();
            files
        })
    }

    /// Cherche tous les chemins contenant `needle` (insensible à la casse). Sert au
    /// sous-commande `find` de la ligne de commande, pratique pour retrouver le nom exact
    /// d'un asset avant de le charger.
    pub fn find(&self, needle: &str) -> Vec<String> {
        let needle = needle.to_lowercase().replace('/', "\\");
        let mut hits: Vec<String> = self
            .packs()
            .keys()
            .chain(self.loose_files.keys())
            .filter(|k| k.contains(&needle))
            .cloned()
            .collect();
        for archive in &self.archives {
            hits.extend(archive.paths().filter(|p| p.contains(&needle)).map(|p| p.to_string()));
        }
        hits.sort();
        hits.dedup();
        hits
    }
}

/// Les vidéos sont lues directement sur disque, même sans monter les archives (commande `bink`).
pub(crate) fn open_video(data: &Path, name: &str) -> std::io::Result<std::fs::File> {
    use std::fs::File;

    // Ne pas parcourir Data pour le chemin habituel, ni masquer un refus d'accès.
    let missing = match File::open(data.join("Video").join(name)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => e,
        result => return result,
    };

    // Sur un disque sensible à la casse, Video et video peuvent coexister.
    // À chaque niveau, le nom exact gagne, puis la première variante par ordre lexical.
    let mut dirs: Vec<_> = data
        .read_dir()?
        .flatten()
        .filter(|e| e.file_name().eq_ignore_ascii_case("Video") && e.path().is_dir())
        .map(|e| (e.file_name() != "Video", e.path()))
        .collect();
    dirs.sort_unstable();
    for (_, dir) in dirs {
        let found = dir
            .read_dir()?
            .flatten()
            .filter(|e| e.file_name().eq_ignore_ascii_case(name) && e.path().is_file())
            .map(|e| (e.file_name() != name, e.path()))
            .min();
        if let Some((_, path)) = found {
            return File::open(path);
        }
    }
    Err(missing)
}

/// Parcourt récursivement `Data\` pour indexer les fichiers libres, en ignorant les archives
/// elles-mêmes et les dossiers lus séparément ou inutilisés.
fn index_loose_files(data_path: &Path) -> HashMap<String, PathBuf> {
    /// Dossiers hors de l'index. Les vidéos sont ouvertes à la demande par `open_video`.
    ///
    /// `Music\` et `Sound\` en faisaient partie tant qu'il n'y avait pas de son : ils y sont
    /// rentrés le jour où il a fallu jouer les 199 musiques et les 48 chansons de radio que le
    /// jeu pose là en fichiers libres, hors de toute archive. Le coût est nul — 247 entrées
    /// contre les 180 869 des archives — mais les sauter les rendait tout bonnement introuvables.
    const SKIPPED_DIRS: &[&str] = &["video", "shaders"];

    let mut out = HashMap::new();
    let mut stack = vec![(data_path.to_path_buf(), String::new())];

    while let Some((dir, rel)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let child_rel = if rel.is_empty() { name.clone() } else { format!("{rel}\\{name}") };

            let Ok(file_type) = entry.file_type() else { continue };
            if file_type.is_dir() {
                if rel.is_empty() && SKIPPED_DIRS.contains(&name.to_lowercase().as_str()) {
                    continue;
                }
                stack.push((entry.path(), child_rel));
            } else if file_type.is_file() {
                // Les .bsa/.esm/.esp ne sont pas des assets adressables par le VFS.
                let skip = Path::new(&name).extension().is_some_and(|ext| {
                    ["bsa", "esm", "esp", "nam", "txt", "ini"].iter().any(|k| ext.eq_ignore_ascii_case(k))
                });
                if !skip {
                    // Une même clé peut exister sous plusieurs casses sur disque.
                    // Comme pour les archives, départager les variantes par ordre lexical.
                    let path = entry.path();
                    out.entry(normalize_path(&child_rel))
                        .and_modify(|old: &mut PathBuf| {
                            if path < *old {
                                old.clone_from(&path);
                            }
                        })
                        .or_insert(path);
                }
            }
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::VirtualFileSystem;
    use std::fs;

    #[test]
    fn steam_reads_declared_folders_not_labels_or_app_sizes() {
        use super::library_path;
        for line in [r#""22380" "123456""#, r#""path" "relatif""#, r#""0""#, r#""path" "/incomplet"#] {
            assert!(library_path(line).is_none());
        }
        let path = std::env::temp_dir().join("Mes jeux");
        let value = path.to_string_lossy().replace('\\', "\\\\");
        assert_eq!(library_path(&format!(r#""label" "{value}""#)), None);
        for key in ["path", "1"] {
            let line = format!("\t\"{key}\"\t\t\"{value}\"\r");
            assert_eq!(library_path(&line), Some(path.clone()));
        }
    }

    #[test]
    fn steam_tries_the_other_spelling_when_the_first_library_is_incomplete() -> std::io::Result<()> {
        let home = std::env::temp_dir().join(format!("fnv-steam-casse-{}", std::process::id()));
        fs::create_dir(&home)?;
        let exact = home.join("steamapps/libraryfolders.vdf");
        let other = home.join("SteamApps/LibraryFolders.vdf");
        let first = home.join("Premier");
        let second = home.join("Disque été");
        let complete = first.join(super::GAME).join("Data");
        let mixed = second.join("SteamApps/Common/FALLOUT NEW VEGAS/data");
        for dir in [exact.parent().unwrap(), other.parent().unwrap(), &complete, &mixed] {
            fs::create_dir_all(dir)?;
        }
        let list = |dir: &std::path::Path| {
            let path = dir.to_string_lossy().replace('\\', "\\\\");
            format!("\"path\" \"{path}\"\r\n")
        };
        fs::write(mixed.join("falloutnv.ESM"), [2])?;
        // Sur un disque insensible à la casse, la seconde écriture remplace la première.
        fs::write(&exact, list(&first))?;
        fs::write(&other, list(&second))?;
        let data = super::steam_game(std::iter::once(home.as_path())).unwrap();
        assert_eq!(fs::read(data.join("falloutnv.ESM"))?, [2]);
        fs::write(complete.join(crate::DEFAULT_ESM), [1])?;
        fs::write(&exact, list(&first))?;
        let data = super::steam_game(std::iter::once(home.as_path())).unwrap();
        assert_eq!(fs::read(data.join(crate::DEFAULT_ESM))?, [1]);
        fs::remove_dir_all(home)
    }

    #[test]
    fn steam_skips_a_partial_install_on_another_disk() -> std::io::Result<()> {
        let id = std::thread::current().id();
        let home = std::env::temp_dir().join(format!("fnv-lib-{}-{id:?}", std::process::id()));
        fs::create_dir(&home)?;
        let steam = home.join(".local/share/Steam");
        let other = home.join("Disque été");
        let first = steam.join(super::GAME).join("Data");
        let second = other.join(super::GAME).join("data");
        fs::create_dir_all(&first)?;
        fs::create_dir_all(&second)?;
        let mut vdf = b"\"libraryfolders\"\n{\n".to_vec();
        for (index, dir) in [&steam, &other].into_iter().enumerate() {
            let path = dir.to_string_lossy().replace('\\', "\\\\");
            vdf.extend_from_slice(format!("  \"{index}\"\n  {{\n    \"path\" \"{path}\"\n").as_bytes());
            vdf.extend_from_slice(b"    \"label\" \"Priv\xe9\"\n  }\n");
        }
        vdf.extend_from_slice(b"}\n");
        fs::write(steam.join("steamapps/libraryfolders.vdf"), vdf)?;
        assert!(super::steam_game(std::iter::once(steam.as_path())).is_none());
        fs::write(second.join("fALLOUTnv.ESM"), [2])?;
        let data = super::steam_game(std::iter::once(steam.as_path())).unwrap();
        assert_eq!(fs::read(data.join("fALLOUTnv.ESM"))?, [2]);
        #[cfg(target_os = "linux")]
        {
            assert_eq!(super::steam_data(&home, None), second);
            fs::write(first.join("FalloutNV.esm"), [1])?;
            assert_eq!(super::steam_data(&home, None), first);
        }
        fs::remove_dir_all(home)
    }

    #[test]
    fn steam_skips_an_installation_without_any_archives() -> std::io::Result<()> {
        let home = std::env::temp_dir().join(format!("fnv-steam-bsa-{}", std::process::id()));
        fs::create_dir(&home)?;
        let steam = home.join(".local/share/Steam");
        let other = home.join("Autre disque");
        let first = steam.join(super::GAME).join("Data");
        let second = other.join(super::GAME).join("data");
        for (dir, id) in [(&first, 1), (&second, 2)] {
            fs::create_dir_all(dir)?;
            fs::write(dir.join(crate::DEFAULT_ESM), [id])?;
        }
        let path = other.to_string_lossy().replace('\\', "\\\\");
        fs::write(steam.join("steamapps/libraryfolders.vdf"), format!("\"path\" \"{path}\"\r\n"))?;
        let locate = || super::steam_game(std::iter::once(steam.as_path())).unwrap();
        assert_eq!(fs::read(locate().join(crate::DEFAULT_ESM))?, [1]);
        fs::write(second.join("Fallout - Meshes.BsA"), [])?;
        let found = fs::read(locate().join(crate::DEFAULT_ESM))?;
        #[cfg(target_os = "linux")]
        let from_home = fs::read(super::steam_data(&home, None).join(crate::DEFAULT_ESM))?;
        fs::write(first.join("Update.bsa"), [])?;
        assert_eq!(fs::read(locate().join(crate::DEFAULT_ESM))?, [1]);
        fs::remove_dir_all(home)?;
        assert_eq!(found, [2]);
        #[cfg(target_os = "linux")]
        assert_eq!(from_home, [2]);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn finds_steam_data_without_using_an_empty_install() -> std::io::Result<()> {
        let id = std::thread::current().id();
        let home = std::env::temp_dir().join(format!("fnv-steam-{}-{id:?}", std::process::id()));
        fs::create_dir(&home)?;
        let game = "steamapps/common/Fallout New Vegas/Data";
        let xdg = home.join("Mes données");
        let classic = home.join(".local/share/Steam").join(game);
        let flatpak = home
            .join(".var/app/com.valvesoftware.Steam/.local/share/Steam")
            .join(game)
            .with_file_name("data");
        let custom = xdg.join("Steam").join(game);
        for dir in [&classic, &flatpak, &custom] {
            fs::create_dir_all(dir)?;
        }
        fs::write(flatpak.join("falloutnv.ESM"), [1])?;
        let selected = super::steam_data(&home, Some(&xdg));
        assert_eq!(fs::read(selected.join("falloutnv.ESM"))?, [1]);
        fs::write(classic.join("FalloutNV.esm"), [])?;
        assert_eq!(super::steam_data(&home, Some(&xdg)), classic);
        let other = custom.with_file_name("DATA");
        if !other.exists() {
            fs::create_dir(&other)?;
            fs::write(other.join("FalloutNV.esm"), [])?;
            assert_eq!(super::steam_data(&home, Some(&xdg)), other);
        }
        fs::write(custom.join("FalloutNV.esm"), [])?;
        assert_eq!(super::steam_data(&home, Some(&xdg)), custom);
        assert_eq!(super::steam_data(&home, Some(std::path::Path::new("relatif"))), classic);
        fs::remove_dir_all(home)
    }

    fn read_marker(archives: &[(&str, u8)]) -> Vec<u8> {
        // BSA 104 minimale : un dossier Test, un fichier Marque.bin non compressé.
        let mut bsa = b"BSA\0".to_vec();
        for word in [
            104_u32, 36, 3, 1, 1, 5, 11, 0, // en-tête
            0, 0, 1, 63,                    // dossier
        ] {
            bsa.extend(word.to_le_bytes());
        }
        bsa.extend(b"\x05Test\0");
        // Un fichier d'un octet à l'offset 85.
        for word in [0_u32, 0, 1, 85] {
            bsa.extend(word.to_le_bytes());
        }
        bsa.extend(b"Marque.bin\0");

        let id = std::thread::current().id();
        let dir = std::env::temp_dir().join(format!("fnv-vfs-{}-{id:?}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        for &(name, marker) in archives {
            bsa.push(marker);
            fs::write(dir.join(name), &bsa).unwrap();
            bsa.pop();
        }
        let bytes = VirtualFileSystem::mount(&dir).and_then(|vfs| vfs.read("Test/Marque.bin"));
        fs::remove_dir_all(dir).unwrap();
        bytes.unwrap()
    }

    #[test]
    fn a_replacement_ignores_the_archived_center() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("fnv-lod-{}-{:?}", std::process::id(), std::thread::current().id()));
        fs::create_dir(&dir)?;
        let file = dir.join("bloc.nif");
        let key = r"meshes\bloc.nif";
        let mut vfs = VirtualFileSystem::default();
        vfs.remember_lod(key, [8., 3.]);
        let far = |p: [f32; 2]| p[0] < 0.;
        assert!(vfs.read_lod(key, far).is_none());

        // Le nouveau modèle peut avoir son centre dans une autre cellule.
        fs::write(&file, [1])?;
        vfs.packs.get_mut().unwrap().insert(key.into(), file.clone());
        assert_eq!(vfs.read_lod(key, far), Some((vec![1], false)));
        vfs.packs.get_mut().unwrap().clear();
        fs::write(&file, [2])?;
        vfs.loose_files.insert(key.into(), file.clone());
        assert_eq!(vfs.read_lod(key, far), Some((vec![2], false)));
        fs::remove_file(file)?;
        fs::remove_dir(dir)
    }

    #[test]
    fn attack_files_are_sorted_and_belong_to_one_mount() {
        let mut vfs = VirtualFileSystem::default();
        for path in ["Mod/AttackRight_Bite.KF", "Mod/idle.kf", "Mod/AttackLeft.kf", "Sound/Attack.wav"] {
            vfs.loose_files.insert(super::normalize_path(path), path.into());
        }
        assert_eq!(vfs.attack_files(), [r"mod\attackleft.kf", r"mod\attackright_bite.kf"]);
        assert!(VirtualFileSystem::default().attack_files().is_empty());
    }

    #[test]
    fn mounts_mixed_case_update() {
        assert_eq!(read_marker(&[("uPDATE.BSA", 1)]), [1]);
    }

    #[test]
    fn preserves_archive_priority_with_mixed_case_names() {
        let files = [
            ("Fallout - Misc.bsa", 1),
            ("uPDATE.BSA", 2),
            ("deadmoney - MAIN.BSA", 3),
            ("a.bsa", 4),
            ("Z.bsa", 5),
        ];
        assert_eq!(read_marker(&files[..2]), [2]);
        assert_eq!(read_marker(&files[..3]), [3]);
        assert_eq!(read_marker(&files), [4]);
    }

    #[test]
    fn prefers_exact_official_name_then_first_variant_in_lexical_order() {
        // Le gagnant est écrit en dernier pour les disques insensibles à la casse.
        assert_eq!(read_marker(&[("update.bsa", 1), ("UPDATE.BSA", 2)]), [2]);
        assert_eq!(read_marker(&[("UPDATE.BSA", 2), ("Update.bsa", 3)]), [3]);
    }

    fn read_video(files: &[(&str, &str)]) -> std::io::Result<String> {
        let id = std::thread::current().id();
        let data = std::env::temp_dir().join(format!("fnv-video-{}-{id:?}", std::process::id()));
        fs::create_dir(&data).unwrap();
        for &(path, marker) in files {
            let path = data.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, marker).unwrap();
        }
        let result = super::open_video(&data, "Intro.bik").and_then(std::io::read_to_string);
        fs::remove_dir_all(data).unwrap();
        result
    }

    #[test]
    fn finds_video_with_mixed_case_directory_and_file() {
        assert_eq!(read_video(&[("vIdeo/iNTRO.Bik", "film")]).unwrap(), "film");
        let missing = read_video(&[("Video/Intro.bik.bak", "copie")]).unwrap_err();
        assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn prefers_exact_video_then_a_stable_variant() {
        let files = [
            ("video/Intro.bik", "autre dossier"),
            ("Video/intro.bik", "minuscule"),
            ("Video/INTRO.BIK", "majuscule"),
            ("Video/Intro.bik", "exact"),
        ];
        assert_eq!(read_video(&files[..3]).unwrap(), "majuscule");
        assert_eq!(read_video(&files).unwrap(), "exact");
    }
}
