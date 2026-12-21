# Inspecteur de plugins

Cet outil répond à deux questions courantes quand une partie réagit autrement
après un changement de mods. Quels fichiers remplacent le même objet ? Quels
plugins de la sauvegarde sont encore disponibles dans mon profil ?

## Premier essai

Sous Windows, placez `Plugins.cmd` avec `fnv_rengine.exe` dans un dossier
accessible en écriture, en dehors de `Data`. Glissez le dossier `Data` sur
`Plugins.cmd`. Ouvrez le fichier `plugins-….html` créé à côté de l’exécutable
dans un navigateur récent. Le rapport fonctionne hors ligne.

En ligne de commande, depuis la racine du dépôt, choisissez une sortie neuve.

```console
cargo run --locked --release -- --data "D:\Jeux\FalloutNV\Data" plugins mods.html
cargo run --locked --release -- --data "D:\Jeux\FalloutNV\Data" plugins mods.json
```

La commande lit les fichiers ordinaires `.esm` et `.esp` à la racine du dossier.
Attendez la fin de toute copie de fichiers. Un changement de taille, de date
ou de liste observé entre les deux relevés interrompt l’analyse. Le répertoire
de sortie doit exister. Un rapport existant est préservé. Une erreur
d’écriture peut laisser un fichier incomplet à écarter.

## Essayer un changement

1. **Importer** accepte une sélection comme `plugins.txt` (UTF-8 ou
   Windows-1252). Une ligne par plugin, commentaires commençant par `#` ou
   `;`. En présence d’astérisques, seules les lignes marquées sont activées.
   Pour imposer un ordre, choisissez l’option de liste ordonnée. Incluez les
   maîtres. Les plugins omis sont désactivés. Le fichier de sélection seul
   conserve l’ordre estimé du rapport.
2. Cliquez sur **Fixer la référence** si vous voulez partir de ce profil.
   Dans **Tous les plugins**, sélectionnez un mod pour lire les effets prévus
   d’un retrait ou d’une activation, y compris les dépendances indirectes.
   Cette prévision compare le prochain choix à la simulation courante.
   Elle porte sur tous les objets suivis.
3. Essayez **Simuler le retrait** ou déplacez les plugins avec les flèches.
   Les compteurs en haut comparent la simulation à la référence.
   **Replacer les maîtres** réactive et avance les maîtres disponibles si
   nécessaire. Un maître absent doit être retrouvé sur le disque, puis il
   faut refaire le rapport.
4. Cliquez sur **Écarts** et choisissez **Tous les plugins** pour voir tous les
   changements connus de fournisseur, même ceux des dépendants. Ouvrez une
   ligne pour voir la chaîne des versions et les FormID tels qu’ils sont
   stockés dans chaque fichier. **Revenir à la référence** annule la simulation.
5. **Exporter** enregistre les deux choix sous forme de scénario JSON, ou
   les écarts mesurables indépendamment des filtres. Un scénario exige les mêmes
   noms de plugins à l’import. Les résultats sont recalculés avec le rapport
   ouvert. Deux éditions d’un mod peuvent porter le même nom.

## Comparer une partie

**Vérifier une sauvegarde** lit dans le navigateur quatre portions d’un fichier
PC New Vegas `.fos` v48. Il examine la signature, la version, les dimensions
de la miniature, la taille de la table et les noms des plugins. Il saute le
personnage, les pixels et les données de partie. La sauvegarde reste intacte.
Les rangs ne sont comparés qu’entre fichiers communs disponibles, afin qu’une
absence au début de la liste ne décale pas artificiellement tout le diagnostic.

Si chaque nom est retrouvé, **Simuler cet ordre** reproduit la sélection
dans la page. Un plugin présent peut encore être bloqué par ses dépendances.
Un accord des noms et de l’ordre ne valide ni le contenu des plugins ni la
compatibilité de la sauvegarde. Fermer le panneau oublie la liste de la
sauvegarde et conserve la simulation.

## Ce que mesure le rapport

- Le point de départ coche tous les plugins trouvés. C’est une estimation
  fondée sur le drapeau de maître TES4 et la date de modification croissante.
  Les égalités sont départagées par nom en ordre inverse. Les maîtres sont
  avancés avant leurs dépendants. La simulation ne lit et ne modifie aucun
  profil du gestionnaire de mods. Avec un dossier virtualisé, lancez la
  commande dans le contexte qui rend les plugins visibles.
- Le premier octet du FormID est local au plugin. Un objet est donc regroupé
  par fichier d’origine (liste `MAST` puis le plugin courant) et par ses 24
  bits de poids faible. Les identifiants nuls ou hors table sont signalés et
  exclus. Les objets sans remplacement, retrait ou doublon sont omis.
- La dernière version disponible est retenue. **Conflits** compte les objets
  dont au moins deux plugins actifs remplacent la définition d’origine.
  **Suppressions** compte les drapeaux de retrait de la version retenue.
  Un correctif intentionnel peut apparaître dans ces deux catégories. L’outil
  saute les corps d’enregistrement, y compris les corps compressés. Il ne
  compare ni les champs modifiés ni les ressources BSA.
- Une origine absente, un type contradictoire ou un doublon actif dans un
  fichier rendent la priorité indéterminée. **Écarts** exclut les résultats
  indéterminés d’un côté ou de l’autre. Les fichiers illisibles, les cycles
  et les maîtres manquants sont signalés. Un rapport généré avec succès peut
  donc contenir des alertes.
- Le rapport et les exports peuvent révéler des noms de mods et des choix
  de profil. Vérifiez-les avant tout partage. Aucune archive ni sauvegarde
  n’est jointe. Fermer la page efface les choix non exportés.

Le format JSON `rengine-plugins-1` utilise des indices dans `plugins`. Les
tableaux `by_date` et `order` donnent le tri initial et l’ordre proposé.
Chaque entrée de `forms` associe `origin` et `object` à ses `versions`.
La priorité se déduit de l’ordre sélectionné, jamais de l’ordre de stockage
des versions. Les grands HTML embarquent les mêmes données en gzip et
demandent un navigateur avec `DecompressionStream`.

Le lecteur accepte jusqu’à 1 024 fichiers, 254 maîtres par fichier, un en-tête
TES4 de 16 Mio, 128 niveaux de groupes, 10 millions d’enregistrements
résolus et un million de versions détaillées. La simulation attribue au plus
255 indices. Ces limites techniques ne préjugent pas des capacités d’une
installation de New Vegas.

## Reproduire les essais sans jeu

```console
cargo test --locked plugins::
cargo build --locked --release
node outils/test_simulation.cjs
python outils/test_plugins.py target/release/fnv_rengine --exemple exemple
python outils/test_plugins.py target/release/fnv_rengine --grand --exemple volume
python outils/test_interface_plugins.py exemple --grand volume/plugins-demo.html
```

Sous Windows, ajoutez `.exe` au nom du binaire. Utilisez des dossiers
d’exemple inexistants. Node 18+ et Python 3.10+ suffisent pour les essais
du modèle et de la commande. Le dernier contrôle emploie Playwright pour
Python et Chromium hors ligne. Il compare toutes les sélections de huit
plugins et toutes les permutations des cinq ESP valides à un calcul distinct.

### Références de format

- [Ordre des plugins par date dans libloadorder](https://github.com/Ortham/libloadorder/blob/bfe51dab94ef53baceecccf2c048fe083404fd00/doc/src/load_order_mechanisms.md)
- [Tri par date et départage des égalités](https://github.com/Ortham/libloadorder/blob/bfe51dab94ef53baceecccf2c048fe083404fd00/src/load_order/timestamp_based.rs)
- [Identifiants des enregistrements dans esplugin](https://github.com/Ortham/esplugin/blob/407b3e3a19869f6736f8e2196122e9637ad8ec6a/src/record_id.rs)
- [Structure FOS de REngine](../src/saves/fos.rs)
