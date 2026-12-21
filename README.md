# FNV_REngine

## Comparer les plugins et vérifier une sauvegarde

`cargo run --release -- --data "D:\Jeux\FalloutNV\Data" plugins plugins.html`
crée un [rapport interactif hors ligne](outils/PLUGINS.md). Ouvrez-le pour
prévoir les effets du retrait d’un mod, comparer deux ordres ou retrouver les
plugins manquants d’une sauvegarde FOS v48. La simulation laisse le profil intact.

## Nouvelle partie

Le moteur lit les données de Fallout New Vegas depuis l’installation Steam locale.
Sous Linux, il recherche le jeu dans les emplacements habituels de Steam et de Steam
Flatpak. Sous Linux et Windows, il consulte aussi les bibliothèques déclarées par Steam
sur les autres disques. Pour une copie du jeu ou pour choisir entre deux installations,
indiquez le dossier `Data` avec `--data`. Ce chemin a la priorité.

- `cargo run --release` ouvre le menu principal. Choisissez **Nouvelle partie**.
- `cargo run --release -- --skip-intro --radius 2` commence directement chez Doc Mitchell
  et limite le chargement extérieur pour un essai rapide.
- `cargo run --release -- --play` conserve le démarrage libre dans la Mojave.

Pendant la vidéo, **Échap**, **Espace**, **Entrée** ou un **clic gauche** passent l’intro.
La fin normale de la vidéo et l’absence du fichier vidéo mènent au même réveil.

Chez Doc Mitchell, **Espace**, **Entrée** ou un **clic gauche** avancent d’une réplique.
Saisissez votre nom puis validez avec **Entrée**. Un champ vide conserve le nom par défaut.
**Échap** rend immédiatement la main. La création du personnage suit celle du jeu :
le Reflectron pour l'apparence, la machine Vit-o-Matic pour le S.P.E.C.I.A.L., puis les
compétences de prédilection et les traits.

## Carte du Pip-Boy

Dans **Données**, ouvrez la carte du monde avec **Q/D** (A/D sur QWERTY). **↑/↓** parcourent
les lieux connus, **Début** revient au joueur. Déplacez le fond au clic gauche maintenu,
zoomez avec la molette ou **Page précédente / suivante**. Pour l'ouvrir au lancement,
utilisez `--play --menu monde` ou `--play --menu locale`. Le nord est en haut des deux cartes
et la flèche suit la direction du regard.

La **carte locale** montre le relief chargé, les surfaces praticables et les portes qui
changent de zone. **↑/↓** parcourent ces portes. À l'extérieur, elle couvre la cellule
du joueur et ses huit voisines. Dans un bâtiment, elle superpose les étages en éclaircissant
les sols proches de la hauteur du joueur. Les pièces sans plan de marche gardent leurs portes.

La carte utilise les limites et l'image du monde courant. Les lieux sont révélés par
les quêtes (`ShowMap`) ou à proximité (rayon `XRDS`, à défaut une demi-cellule). Les parties
`.reng` conservent les découvertes. Une ancienne partie ou un import `.fos` commence avec
les lieux visibles du plugin. Pas encore de voyage rapide ni de gain d'XP à la découverte.

## Armes

Une arme s'équipe depuis l'onglet **Objets** du Pip-Boy avec **Entrée**. Le **clic gauche**
la sort puis tire, **R** recharge. Le compteur de munitions s'affiche sous la jauge des PA.
À Goodsprings, les bouteilles de Sunny Smiles comptent les tirs comme dans le jeu.
Les dégâts aux personnages et l'arme vue en main restent à implémenter.

## Options

Ouvrez **Options → Audio** depuis le menu principal ou la pause. Avec les fichiers XML
du jeu, `cargo run --release -- --menu audio` y mène directement.

Sélectionnez une ligne avec **↑ ↓** et réglez le volume avec **← →**, la molette
ou en faisant glisser la jauge. Le son change immédiatement. **R** ou **Par défaut**
rétablit les cinq volumes de l’installation. **Échap** remonte d’un écran.

**Options → Commandes** ou `cargo run --release -- --menu commandes` ouvre
les réglages de visée. Au centre de la jauge, la caméra garde sa sensibilité
habituelle. Cinq crans à gauche la divisent par deux, cinq à droite la doublent.
La plage va de ×0,25 à ×4. Sur **Inverser Y**, appuyez sur **Entrée** ou cliquez
sur la valeur pour changer le sens vertical. Le curseur des menus reste inchangé.

**Options → Affichage** ou `cargo run --release -- --menu affichage` permet de
changer la synchronisation verticale et de limiter les images par seconde.
**← →** parcourt les valeurs proposées. **Entrée** revient à **Libre** après 360.
Pour une autre limite, par exemple 58, indiquez `iFPSLimit=58` dans la section
`[Display]` de `Display.ini`. REngine accepte de 15 à 360, ou 0 pour **Libre**.
Le pilote et la synchronisation verticale peuvent imposer une cadence inférieure.

**Échelle 3D** réduit la définition du décor sans réduire les menus, les textes
ou le viseur. À 50 % sur un écran 1920 × 1080, la scène est calculée en
960 × 540. À 100 % le rendu garde sa définition native. La clé `iRenderScale`
accepte tout pourcentage entier de 50 à 100. Les captures et `--bench` utilisent
la même échelle que la fenêtre.

Activez **FSR 1** pour agrandir la scène avec le filtre de contours EASU puis
le renforcement de netteté RCAS. Depuis 100 %, l’activation propose 67 %.
Si vous avez déjà réduit l’échelle, elle reste en place. Désactiver FSR revient
au filtrage bilinéaire. Repasser à 100 % coupe l’agrandissement, y compris si
`bFSR1=1` figure dans le profil. Le coût des deux passes dépend du GPU.
Le [portage WGSL](src/render/fsr.wgsl) reprend
[FidelityFX Super Resolution 1.0.2 d’AMD](https://github.com/GPUOpen-Effects/FidelityFX-FSR/tree/a21ffb8f6c13233ba336352bdff293894c706575)
sous licence MIT. La notice figure en tête du fichier.

La qualité des **textures** prend effet au prochain chargement de scène.
**Élevée** conserve la définition d’origine. **Normale** et **Basse** sautent
respectivement un et deux niveaux du DDS, dans la limite des niveaux utilisables.
Pour une texture de 1024 × 1024 avec une chaîne complète, cela donne 512 × 512
et 256 × 256. Les images à un seul niveau, les menus et les polices gardent
leur taille. Dans `[Display]`, `iTexMipMapSkip` vaut 0 pour **Élevée**, 1 pour
**Normale** et 2 pour **Basse**.

**Local x2** (expérimental) ajoute un niveau de détail aux textures de couleur
BC1 opaques des objets proches. Le moteur affiche d’abord les originaux. Un fil
de calcul compare ensuite le filtre au bilinéaire sur trois niveaux connus de
chaque DDS. En cas de doute, le moteur garde l’original. Les normales, la
transparence et les menus restent inchangés. Le filtre traite les dimensions
multiples de 32 entre 32 et 1024, avec au moins quatre niveaux. La scène accepte
au plus 128 Mio de blocs BC1 supplémentaires.

Pour l’activer dans `Display.ini`, réglez `iTexMipMapSkip=0` et
`bTextureUpscale=1` dans `[Display]`. Le cache `Textures/x2` du profil
REngine garde les résultats récents sur disque (512 Mio par défaut,
`iTextureCacheMiB` de 16 à 8192). Vous pouvez effacer ce cache moteur fermé.
Les fichiers du jeu restent intacts. Pour comparer avec **Élevée**, repassez
à `bTextureUpscale=0` et rechargez la scène. `--screenshot` et `--bench`
attendent le traitement jusqu’à 60 secondes avant la capture ou la mesure.
En jeu, même avec F2, le rendu continue pendant le calcul.

**R** réinitialise uniquement la rubrique ouverte. En quittant la page, REngine
enregistre les changements dans `Audio.ini`, `Controls.ini` ou `Display.ini`, sous
`Documents/My Games/FalloutNV/REngine` du profil courant. Les réglages de départ
proviennent de l’installation quand ils existent. Les fichiers du jeu restent intacts.

Pour vérifier les cibles avec vos propres XML et polices, lancez
`cargo test --release -- --ignored installed_audio_menu installed_controls_menu installed_display_menu`.
Si nécessaire, indiquez le dossier `Data` dans la variable d’environnement
`FNV_DATA` avant le test.

## Sauvegarder et charger

**Continuer** reprend la partie la plus récente. **Charger** affiche les parties REngine
et New Vegas avec leur miniature, le personnage, le niveau, la durée et le lieu.
Parcourez la liste avec les flèches, les touches Page précédente et Page suivante ou
la molette. Validez avec Entrée ou un clic. Échap ferme la liste.

- **Échap → Sauvegarder la partie** crée un nouveau fichier après le réveil.
- **F5** remplace la sauvegarde rapide REngine. **F9** la recharge immédiatement.
- Le passage d'une porte avec changement de zone actualise la sauvegarde automatique.

Par défaut, le moteur cherche les `.fos` dans `Documents/My Games/FalloutNV/Saves`
du dossier personnel. Sous Linux, si le dossier `Data` appartient à une installation
Steam, **Charger** et **Continuer** lisent aussi les `.fos` de son profil Proton.
Les parties natives `.reng` restent dans le sous-dossier `REngine` du dossier habituel,
y compris `Rapide.reng` et `Auto.reng`. Utilisez `--save-dir` pour choisir un autre
dossier ou limiter la recherche à ce dossier.
Les parties natives gardent la fiche du personnage, la position, la caméra, l'horloge,
l'inventaire, les objets ramassés, les quêtes et l'état de la machine de scripts.
L'aperçu reste lisible sans décompresser la partie.

### Échanger une partie avec Fallout New Vegas

Ouvrez un **FOS** avec **Charger**. Pour revenir au jeu d'origine, l'option
`--export-fos` en ligne de commande crée un nouveau fichier et laisse l'original intact.
Une sauvegarde `.reng` issue d'un import contient aussi le modèle FOS compressé.
Si vous avez commencé dans REngine, indiquez un modèle avec `--fos-template`.
Dans ce cas, les objets du modèle absents du sac REngine sont conservés.

**Compatibilité partielle, format PC v48.** Le moteur transfère la position dans le
Mojave ou un intérieur reconnu du jeu de base, l'orientation, l'heure, les jours écoulés,
le nom, le niveau affiché, le S.P.E.C.I.A.L., le karma, l'XP et les quantités d'objets.
Il lit aussi les étapes et objectifs de quête reconnus. À l'export, les quêtes, scripts,
changements du monde, aptitudes et propriétés de l'équipement restent ceux du modèle.
Les PV et compétences sont recalculés à l'import. Un objet ramassé dans REngine peut
donc encore se trouver dans le monde du jeu d'origine. Les zones de DLC, les extensions
de format inconnues et les fichiers annexes NVSE ne sont pas pris en charge.
Gardez le même ordre de plugins dans New Vegas et conservez votre partie native.

### Exemples PowerShell

```powershell
$saves = "$HOME\Documents\My Games\FalloutNV\Saves"
cargo run --release -- --load "$saves\quicksave.fos" --save-as .\partie.reng
cargo run --release -- --load .\partie.reng --export-fos "$saves\Retour.fos"
cargo run --release -- --load .\autre.reng --fos-template "$saves\autosave.fos" --export-fos "$saves\Copie.fos"
```

Les options `--save-as` et `--export-fos` exécutent d'abord les éventuelles commandes
`--commande`, écrivent dans un fichier neuf puis quittent le moteur. Sans ces options,
`--load` ouvre la partie pour jouer. Pour tester vos propres fichiers sans les modifier,
lancez `cargo test saves::tests::installed_fos_roundtrips -- --ignored`.
