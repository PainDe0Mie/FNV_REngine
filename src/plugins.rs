//! Inventaire indépendant du chargement du jeu. Dans un FormID sur disque,
//! l'octet de poids fort est un indice local dans la liste MAST du fichier.
//! Deux plugins peuvent donc écrire le même objet avec des octets différents.

mod reader;
#[cfg(test)]
mod tests;

use serde::{Serialize, Serializer};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Write};
use std::path::Path;
use std::time::SystemTime;

const MAX_PLUGINS: usize = 1024;
const MAX_RECORDS: usize = 10_000_000;
const MAX_VERSIONS: usize = 1_000_000;
const PAGE: &str = include_str!("plugins/report.html");

#[derive(Debug, PartialEq)]
struct Source {
    name: String,
    key: String,
    len: u64,
    modified: SystemTime,
}

fn snapshot(dir: &Path) -> io::Result<(Vec<Source>, usize)> {
    let mut files = Vec::new();
    let mut skipped = 0;
    for item in fs::read_dir(dir)? {
        let entry = item?;
        if !entry
            .path()
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("esm") || ext.eq_ignore_ascii_case("esp"))
        {
            continue;
        }
        if !entry.file_type()?.is_file() {
            skipped += 1;
            continue;
        }
        let meta = entry.metadata()?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "nom de plugin non Unicode"))?;
        if files.len() >= MAX_PLUGINS {
            return Err(io::Error::other("plus de 1 024 plugins dans ce dossier"));
        }
        files.push(Source {
            key: name.to_uppercase(),
            name,
            len: meta.len(),
            modified: meta.modified()?,
        });
    }
    files.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    if files.is_empty() {
        return Err(io::Error::other(
            "aucun plugin ESM ou ESP à la racine de Data",
        ));
    }
    Ok((files, skipped))
}

#[derive(Debug, Serialize)]
struct Dependency {
    name: String,
    plugin: Option<usize>,
}

#[derive(Debug, Default, Serialize)]
struct Plugin {
    name: String,
    master: bool,
    masters: Vec<Dependency>,
    declared: u32,
    groups: u64,
    records: u64,
    overrides: u64,
    deleted: u64,
    null_ids: u64,
    unresolved: u64,
    problem: Option<String>,
}

fn signature<S: Serializer>(bytes: &[u8; 4], writer: S) -> Result<S::Ok, S::Error> {
    writer.serialize_str(std::str::from_utf8(bytes).unwrap_or("????"))
}

#[derive(Debug, Serialize)]
struct Record {
    #[serde(skip)]
    origin: u16,
    #[serde(skip)]
    object: u32,
    source: u16,
    slot: u8,
    #[serde(serialize_with = "signature")]
    kind: [u8; 4],
    deleted: bool,
}

#[derive(Serialize)]
struct Chain<'a> {
    origin: u16,
    object: u32,
    versions: &'a [Record],
}

#[derive(Default)]
struct Inventory {
    plugins: Vec<Plugin>,
    by_date: Vec<usize>,
    order: Vec<usize>,
    skipped: usize,
    records: Vec<Record>,
}

#[derive(Serialize)]
struct Report<'a> {
    format: &'static str,
    plugins: &'a [Plugin],
    by_date: &'a [usize],
    order: &'a [usize],
    skipped: usize,
    forms: Vec<Chain<'a>>,
}

fn examine(
    dir: &Path,
    source: &Source,
    index: usize,
    names: &HashMap<String, Option<usize>>,
    records: &mut Vec<Record>,
) -> io::Result<Plugin> {
    let mut reader = BufReader::with_capacity(128 * 1024, File::open(dir.join(&source.name))?);
    let (header, start) = reader::metadata(&mut reader, source.len)?;
    let mut plugin = Plugin {
        name: source.name.clone(),
        master: header.master,
        declared: header.declared,
        ..Plugin::default()
    };
    for name in header.masters {
        let entry = names.get(&name.to_uppercase());
        let id = entry.copied().flatten();
        if id.is_none() && plugin.problem.is_none() {
            let reason = if entry.is_some() {
                "Maître ambigu"
            } else {
                "Maître absent"
            };
            plugin.problem = Some(format!("{reason} · {name}"));
        }
        plugin.masters.push(Dependency { name, plugin: id });
    }
    plugin.groups = reader::scan(&mut reader, start, source.len, |item| {
        plugin.records += 1;
        plugin.deleted += u64::from(item.deleted);
        if item.raw == 0 {
            plugin.null_ids += 1;
            return Ok(());
        }
        let slot = (item.raw >> 24) as usize;
        // Le fichier courant occupe la place juste après ses maîtres.
        // Un indice hors table ne doit jamais fusionner deux objets par erreur.
        let origin = if slot == plugin.masters.len() {
            index
        } else if let Some(id) = plugin.masters.get(slot).and_then(|m| m.plugin) {
            plugin.overrides += 1;
            id
        } else {
            plugin.unresolved += 1;
            return Ok(());
        };
        if records.len() >= MAX_RECORDS {
            return Err(io::Error::other(
                "limite de 10 millions d’enregistrements atteinte",
            ));
        }
        records.push(Record {
            origin: origin as u16,
            object: item.raw & 0x00ff_ffff,
            source: index as u16,
            slot: slot as u8,
            kind: item.signature,
            deleted: item.deleted,
        });
        Ok(())
    })?;
    Ok(plugin)
}

/// Les maîtres passent avant leurs dépendants. Un cycle invalide toutes ses
/// étapes, y compris quand il n'existe qu'une auto-référence. Les autres
/// plugins restent exploitables. Parcours itératif pour les longues chaînes.
fn arrange(plugins: &mut [Plugin], initial: &[usize]) -> Vec<usize> {
    let mut done = vec![false; plugins.len()];
    let mut visiting = vec![None; plugins.len()];
    let mut order = Vec::with_capacity(plugins.len());
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for &root in initial {
        if done[root] {
            continue;
        }
        stack.push((root, 0));
        visiting[root] = Some(0usize);
        while let Some(&(id, pos)) = stack.last() {
            if let Some(m) = plugins[id].masters.get(pos) {
                stack.last_mut().unwrap().1 += 1;
                let Some(next) = m.plugin else { continue };
                if let Some(from) = visiting[next] {
                    for &(index, _) in &stack[from..] {
                        plugins[index].problem = Some("Cycle de dépendances".to_owned());
                    }
                } else if !done[next] {
                    visiting[next] = Some(stack.len());
                    stack.push((next, 0));
                }
                continue;
            }
            if plugins[id].problem.is_none()
                && let Some(dep) = plugins[id]
                    .masters
                    .iter()
                    .find(|m| m.plugin.is_some_and(|i| plugins[i].problem.is_some()))
            {
                plugins[id].problem = Some(format!("Maître indisponible · {}", dep.name));
            }
            stack.pop();
            visiting[id] = None;
            done[id] = true;
            order.push(id);
        }
    }
    order
}

fn collect(dir: &Path) -> io::Result<Inventory> {
    let (files, skipped) = snapshot(dir)?;
    collect_snapshot(dir, files, skipped)
}

fn collect_snapshot(dir: &Path, files: Vec<Source>, skipped: usize) -> io::Result<Inventory> {
    let mut names = HashMap::new();
    for (i, file) in files.iter().enumerate() {
        names
            .entry(file.key.clone())
            .and_modify(|v| *v = None)
            .or_insert(Some(i));
    }
    let mut data = Inventory {
        skipped,
        ..Inventory::default()
    };
    for (index, file) in files.iter().enumerate() {
        let begin = data.records.len();
        let result = if names[&file.key].is_none() {
            Err(io::Error::other(
                "plusieurs plugins de même nom sans distinction de casse",
            ))
        } else {
            examine(dir, file, index, &names, &mut data.records)
        };
        let plugin = match result {
            Ok(plugin) => plugin,
            Err(err) => {
                // Aucune version partielle d'un plugin illisible ne peut l'emporter.
                data.records.truncate(begin);
                Plugin {
                    name: file.name.clone(),
                    problem: Some(format!("Lecture impossible · {err}")),
                    ..Plugin::default()
                }
            }
        };
        data.plugins.push(plugin);
    }
    let (after, skipped_after) = snapshot(dir)?;
    if after != files || skipped_after != skipped {
        return Err(io::Error::other(
            "plugins modifiés pendant le relevé, recommencez après la copie",
        ));
    }
    // Estimation pour New Vegas. Le drapeau TES4 détermine le statut de
    // maître. À date égale, départage déterministe par nom en ordre inverse.
    data.by_date = (0..files.len()).collect();
    data.by_date.sort_by(|&a, &b| {
        data.plugins[b]
            .master
            .cmp(&data.plugins[a].master)
            .then_with(|| files[a].modified.cmp(&files[b].modified))
            .then_with(|| files[b].key.cmp(&files[a].key))
    });
    data.order = arrange(&mut data.plugins, &data.by_date);
    data.records
        .sort_unstable_by_key(|r| (r.origin, r.object, r.source, r.slot, r.kind, r.deleted));
    Ok(data)
}

impl Inventory {
    fn report(&self) -> io::Result<Report<'_>> {
        let mut forms = Vec::new();
        let mut count = 0;
        for versions in self
            .records
            .chunk_by(|a, b| a.origin == b.origin && a.object == b.object)
        {
            let r = &versions[0];
            if versions.len() == 1 && r.source == r.origin && !r.deleted {
                continue;
            }
            count += versions.len();
            if count > MAX_VERSIONS {
                return Err(io::Error::other("plus d’un million de versions à afficher"));
            }
            forms.push(Chain {
                origin: r.origin,
                object: r.object,
                versions,
            });
        }
        Ok(Report {
            format: "rengine-plugins-1",
            plugins: &self.plugins,
            by_date: &self.by_date,
            order: &self.order,
            skipped: self.skipped,
            forms,
        })
    }
}

impl Report<'_> {
    /// Les grands rapports répètent les clés et les noms de types pour chaque
    /// version. Comprimer le JSON avant son insertion réduit le texte que le
    /// navigateur doit parcourir. Le fichier .json indépendant ne change pas.
    fn embed(&self, out: &mut impl Write) -> io::Result<()> {
        if self.forms.len() >= 4096 || self.plugins.len() > 256 {
            let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            let mut buffer = BufWriter::new(&mut gzip);
            serde_json::to_writer(&mut buffer, self)?;
            buffer.flush()?;
            drop(buffer);
            let archive = gzip.finish()?;
            out.write_all(br#"{"gzip_hex":""#)?;
            const HEX: &[u8] = b"0123456789abcdef";
            let mut packed = [0; 8192];
            for bytes in archive.chunks(packed.len() / 2) {
                for (i, &byte) in bytes.iter().enumerate() {
                    packed[2 * i] = HEX[(byte >> 4) as usize];
                    packed[2 * i + 1] = HEX[(byte & 15) as usize];
                }
                out.write_all(&packed[..2 * bytes.len()])?;
            }
            return out.write_all(br#""}"#);
        }
        // Un nom ne doit pas pouvoir fermer la balise script, même sous Linux.
        let data = serde_json::to_string(self)?;
        out.write_all(data.replace('<', r"\u003c").as_bytes())
    }

    fn write(&self, out: &mut impl Write, html: bool) -> io::Result<()> {
        if html {
            let (before, after) = PAGE
                .split_once("<!--INVENTAIRE-->")
                .expect("gabarit des plugins");
            out.write_all(before.as_bytes())?;
            self.embed(out)?;
            out.write_all(after.as_bytes())?;
        } else {
            serde_json::to_writer(&mut *out, self)?;
            out.write_all(b"\n")?;
        }
        Ok(())
    }
}

/// La commande ne déclenche ni rendu, ni montage des archives, ni lecture du profil utilisateur.
pub(crate) fn audit(dir: &Path, destination: &Path) -> io::Result<()> {
    let html = match destination.extension().and_then(|s| s.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("html") => true,
        Some(ext) if ext.eq_ignore_ascii_case("json") => false,
        _ => return Err(io::Error::other("choisissez une sortie .html ou .json")),
    };
    if destination.try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "la sortie existe déjà",
        ));
    }
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if parent.canonicalize()?.starts_with(dir.canonicalize()?) {
        return Err(io::Error::other("enregistrez le rapport hors de Data"));
    }
    let inventory = collect(dir)?;
    let report = inventory.report()?;
    let mut out = BufWriter::new(File::create_new(destination)?);
    report.write(&mut out, html)?;
    out.flush()?;
    let blocked = report
        .plugins
        .iter()
        .filter(|p| p.problem.is_some())
        .count();
    println!(
        "[Plugins] {} plugin(s), {} bloqué(s), {} objet(s) à examiner. Rapport : {}",
        report.plugins.len(),
        blocked,
        report.forms.len(),
        destination.display()
    );
    Ok(())
}
