# FNV_REngine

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

## Manettes Xbox et PlayStation

Branchez une manette avant ou pendant la partie. Le moteur utilise la première
reconnue par SDL2, en parallèle du clavier et de la souris. Si SDL2 manque,
le jeu reste utilisable au clavier et à la souris.

- **Windows x64**. Placez `SDL2.dll` à côté de `fnv_rengine.exe` dans
  `target/release` pour `cargo run --release`. Prenez la DLL dans
  [l’archive Windows x64 de SDL2](https://github.com/libsdl-org/SDL/releases/download/release-2.32.10/SDL2-2.32.10-win32-x64.zip).
- **Linux**. Installez la bibliothèque `libSDL2-2.0.so.0` de votre distribution
  (`libsdl2-2.0-0` sous Debian). Vérifiez que votre session a accès à la manette.

Dans **Options → Commandes**, choisissez **Test manette** et validez
avec **A** ou **Croix**. La ligne affiche la famille détectée. Réglez
**Vibrations** à zéro pour les couper, **Zone morte** si un stick dérive et
**Vue manette** pour la vitesse du regard. **Inverser Y** s’applique aussi
au stick qui dirige la caméra. Les choix sont enregistrés dans `Controls.ini`.

**Profil manette** se règle avec les flèches ou en validant la ligne.
**Visée au clic** permet de relâcher LT ou L2 après un appui. Un second appui
ou l’ouverture d’un menu met fin à la visée. Cette option agit aussi sur la garde.

| Profil | Ce qui change en jeu |
| --- | --- |
| New Vegas | Commandes par défaut, détaillées ci-dessous. |
| Fallout 4 | Clic du stick gauche (L3) pour courir en avançant, clic du stick droit (R3) pour se baisser, LB ou L1 pour le V.A.T.S., Affichage ou pavé tactile pour la vue. RB ou R1 sert à attendre. |
| Saut L1/LB | LB ou L1 pour sauter sans lâcher le stick droit, Y ou Triangle pour courir. |
| Gaucher | Stick droit pour marcher, gauche pour regarder. Les clics suivent leurs sticks. |

Le profil inspiré de Fallout 4 coupe la course au deuxième clic, à l’arrêt
ou en visant. Les menus gardent les mêmes boutons pour tous les profils.

| Action | Xbox | PlayStation |
| --- | --- | --- |
| Marcher et regarder | Sticks gauche et droit | Sticks gauche et droit |
| Activer ou quitter la marche lente (Verr. Maj) | Maintenir Bas seul 0,5 s sur la croix | Maintenir Bas seul 0,5 s sur la croix |
| Interagir ou valider | A | Croix |
| Pip-Boy ou retour | B | Rond |
| Dégainer ou recharger | X | Carré |
| Sauter | Y | Triangle |
| Viser ou parer | LT | L2 |
| Attaquer | RT | R2 |
| Courir | LB | L1 |
| Ouvrir le V.A.T.S. | RB | R1 |
| Se baisser | Clic du stick gauche | L3 |
| Changer de vue | Clic du stick droit | R3 |
| Attendre | Affichage | Partage ou clic du pavé tactile si reconnu |
| Mettre en pause | Menu | Options |
| Testeur de VIGUEUR, page précédente / suivante (valide sur la revue) | LT / RT | L2 / R2 |

Dans les menus, utilisez la croix directionnelle ou le stick gauche.
Pour le nom, **→** ajoute une lettre, **↑ ↓** la changent, **←** efface,
**X / Carré** ajoute un espace et **Y / Triangle** change la casse.
**RB / R1** termine une étape de création. Dans le Pip-Boy, **← →** change
d’onglet, **LB / RB** ou **L1 / R1** de rubrique. Sur la carte, le stick
droit déplace la vue, son clic la recentre et les gâchettes règlent le zoom.
Dans le V.A.T.S., sélectionnez avec les directions, ajoutez avec **A / Croix**,
annulez avec **B / Rond**, validez avec **X / Carré**. Pour crocheter,
inclinez le stick gauche et tenez **RT / R2**. Les flèches **← →** de la croix
ajustent l’épingle par crans de 3° (**Page précédente / suivante** au clavier).
Vous pouvez relâcher le stick après cet ajustement sans perdre l’angle choisi.

Les tirs et dégâts commandent les moteurs de vibration quand le pilote le
permet. Les **gâchettes adaptatives** (« Gâch. adapt. ») sont facultatives et
désactivées au départ. Pour les essayer sur DualSense, privilégiez l’USB et la reconnaissance
directe par SDL2. Si Steam Input présente une Xbox, la résistance est indisponible.
L’essai dure moins d’une seconde. En jeu, la résistance augmente à la visée
avec une arme à feu. L’effet de l’arme s’arrête dans les menus et en quittant la fenêtre.
Les vibrations utilisent le mode standard de SDL2.

Au crochetage, une brève vibration indique la butée, la casse ou l’ouverture.
Avec les gâchettes adaptatives activées sur DualSense, **R2** résiste lorsque
l’épingle tremble contre la butée. Relâcher R2 enlève cette résistance.
Tourner avec **A / Croix** laisse les deux gâchettes libres.

## Raccourcis d’objets

Dans **Pip-Boy → Objets**, sélectionnez une arme ou un produit de soin.
Appuyez sur **1** ou **3 à 8** au-dessus des lettres pour lui attribuer une
place. À la manette, maintenez le **clic du stick droit**, choisissez une
direction sur la croix, puis relâchez la direction avant le stick.
Refaire le même geste sur le même objet retire le raccourci.

En jeu, appuyez sur le chiffre pour utiliser l’objet ou équiper l’arme.
À la manette, maintenez la direction pour voir le choix et relâchez-la
pour valider. Pour **Bas**, faites un appui bref. Le maintien pendant
une demi-seconde reste réservé à la marche lente.

| Chiffre | 1 | 3 | 4 | 5 | 6 | 7 | 8 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Croix | ↖ | ↗ | ← | → | ↙ | ↓ | ↘ |

Les raccourcis sont enregistrés avec la partie.

## Changer de munitions

Arme en main, appuyez sur **2** au-dessus des lettres ou relâchez **Haut**
sur la croix. L’arme passe au type compatible suivant dont vous avez
assez de cartouches pour tirer. Le contenu du chargeur retourne dans
le sac avant le rechargement. Le compteur affiche la réserve du type
choisi et la fiche de l’arme équipée en indique le nom.

## DLC

Les DLC installés se chargent avec le jeu, sans option. `--sans-dlc` garde le jeu de base
seul ; une partie enregistrée dans un DLC ne s'y ouvre pas. Un DLC illisible est signalé
dans la console et laissé de côté. Pour visiter un lieu directement :
`cargo run --release -- --play --cellule NVDLC02ZionCanyon`, ou `cell NVDLC01Villa` dans la
console. Dead Money, Old World Blues et Lonesome Road s'ouvrent aussi par leur entrée de la
Mojave ; pour Honest Hearts, le départ avec la caravane reste à vérifier.

## Carte du Pip-Boy

Dans **Données**, ouvrez la carte du monde avec **Q/D** (A/D sur QWERTY). **↑/↓** parcourent
les lieux connus, **Début** revient au joueur. Déplacez le fond au clic gauche maintenu,
zoomez avec la molette ou **Page précédente / suivante**. Pour l'ouvrir au lancement,
utilisez `--play --menu monde` ou `--play --menu locale`. Le nord est en haut des deux cartes
et la flèche suit la direction du regard.

Sur les deux cartes, appuyez sur **Fin**, **Affichage** (Xbox) ou **Partage / Création**
(PlayStation) pour parcourir les objectifs de la quête suivie, sans changer de destination ni de zoom.
Le plan local ne cadre que ceux qui se trouvent dans la zone dessinée.

La **carte locale** montre le relief chargé, les surfaces praticables et les portes qui
changent de zone. **↑/↓** parcourent ces portes. À l'extérieur, elle couvre la cellule
du joueur et ses huit voisines. Dans un bâtiment, elle superpose les étages en éclaircissant
les sols proches de la hauteur du joueur. Les pièces sans plan de marche gardent leurs portes.

La carte utilise les limites et l'image du monde courant. Les lieux sont révélés par
les quêtes (`ShowMap`) ou à proximité (rayon `XRDS`, à défaut une demi-cellule). Les parties
`.reng` conservent les découvertes. Une ancienne partie ou un import `.fos` commence avec
les lieux visibles du plugin. Une découverte peut rapporter de l’expérience.

**À pied.** Sur la carte du monde, désignez un lieu connu et appuyez sur **R**,
**X** sur Xbox ou **Carré** sur PlayStation. La boussole indique le lieu ou la
première porte pour le rejoindre. Ce repère reste distinct des objectifs de quête.
Appuyez à nouveau sur le même lieu pour le retirer. Le chargement d’une partie
l’efface. Le trajet ne tient pas compte des serrures.

**Voyage rapide.** Validez un lieu avec **Entrée**, **A** ou **Croix**, ou cliquez
sur son icône. Le jeu demande confirmation ou indique ce qui empêche le départ.

## Survie

Dans **Stats → État**, **↑/↓** ou les boutons passent d'une page à l'autre : membres, radiations,
effets en cours, puis soif, faim et sommeil en mode Hardcore. **A** prend un RadAway et **X** un Rad-X
depuis la page des radiations. **E** devant une rivière ou un lac fait boire.

Le mode Hardcore se choisit à la sortie de la maison de Doc, ou à tout moment dans
**Options → Jouabilité** pendant une partie. À la console : `sethardcore 1`, et
`setav Dehydration 400` (aussi `Hunger`, `SleepDeprevation`, `RadiationRads`) pour essayer un palier.

## Armes

Une arme s'équipe depuis l'onglet **Objets** du Pip-Boy avec **Entrée**. Le **clic gauche**
la sort puis tire, **R** recharge. Le compteur de munitions s'affiche sous la jauge des PA.
À Goodsprings, les bouteilles de Sunny Smiles comptent les tirs comme dans le jeu.
Un membre assez abîmé s'arrache ou éclate à la mort, selon l'arme et les chances écrites dans le
plugin. Bouteilles et vaisselle se brisent sous les balles.

## Casinos

Achetez des jetons au caissier, puis asseyez-vous : le **blackjack**, les **machines à sous** et la
**roulette** se jouent avec les tables, les menus et les règles de chaque casino. **A/E** baisse ou
monte la mise (Q/E sur QWERTY), les autres touches sont écrites à l'écran, et les boutons se cliquent.
À la roulette, les flèches ou la souris choisissent la case. **R** quitte la table. À la manette,
**LT / RT** règlent la mise. Chaque casino tient le compte de vos gains, offre ses cadeaux, puis
finit par vous interdire ses tables. **F5** attend la fin de la partie. La Caravane manque encore.

Pour essayer une table sans y aller : `casino roulette gomorrah` dans la console
(ou `blackjack`, `machine`).

## Vol à la tire

Accroupissez-vous (**Ctrl**) derrière quelqu'un qui ne vous voit pas : **E** propose alors de lui
faire les poches. Chaque objet pris est un tirage, selon votre Discrétion, la sienne et la valeur de
l'objet. S'il vous surprend, il se retourne contre vous et ne s'y laissera plus prendre. On ne lui
glisse rien, sauf une grenade ou une mine : elle part trois secondes plus tard.

## Corps à corps

Tenez le bouton d'attaque pour un coup puissant, dont la force dépend de votre déplacement, et le clic
droit pour parer de face. Vos adversaires savent faire les deux, chacun selon son style de combat du
jeu : un homme pare trois coups sur dix, un écorcheur jamais, mais un de ses coups sur deux est puissant.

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

### Profils graphiques

Dans **Options → Affichage**, depuis le menu principal ou la pause, choisissez
un **Profil** avec **← →** ou **Entrée**. Vous pouvez ensuite modifier chaque
réglage. La mention **Personnalisé** apparaît dès que vos choix de qualité
s’écartent des cinq profils. Si vous retrouvez les mêmes valeurs, le nom revient.

| Profil | Échelle 3D | Textures au plus | Modèles | Ombres du soleil | Rendu |
|---|---|---|---|---|---|
| Original | 100 % | 1K | Origine | Non | Ciel peint et teinte d’origine |
| Low | 67 % avec FSR 1 | 512 | Origine | 512 | Sans vent ni cartes de normales |
| Medium | 85 % avec FSR 1 | 1K | Moyenne | 1024 | Ciel atmosphérique, ombres des lampes et occlusion |
| High | 100 % | 2K | Élevée | 2048 | Nuages, relief, reflets et lumière indirecte |
| Ultra | 100 % | 4K | Ultra | 4096 | Herbe dense et intérieurs chargés |

Le jeu garde vos réglages au démarrage. Un changement de profil conserve la
synchronisation, la cadence, l’exposition, le budget de mémoire vidéo et les
préférences de jouabilité. Il ne lance aucune installation. Les tailles indiquées
sont des plafonds pour les fichiers disponibles. Le lancer de rayons et FSR 3
se choisissent séparément sur les cartes compatibles.

- **Écran** règle la cadence, l’échelle 3D, l’agrandissement et l’anticrénelage.
- **Détails** règle les textures, les modèles, les normales, les matières,
  le relief et la peau. Sans les normales, le relief du sable et de la terre
  reste visible, mais les textures ne montrent plus leurs creux. Quel que soit
  ce réglage, un modèle s’allège de lui-même en s’éloignant, d’un quart de pixel
  au plus. Les buissons et les arbres vont jusqu’à trois fois plus loin que dans le jeu.
- **Éclairage** règle les ombres, l’occlusion, les rayons de lumière, les rebonds,
  les reflets et le lancer de rayons.
- **Image** règle la teinte, l’exposition et le halo des sources lumineuses.
  **Exposition auto** l’ajuste à ce que vous regardez, comme un œil : le désert éblouit
  un instant quand on sort d’une maison, et un recoin sombre se lit mieux. Éteinte,
  l’exposition ne dépend que de l’heure et du lieu.
- **Animations améliorées** fait aussi vivre les visages : les yeux passent d’un point à
  l’autre de la personne en face et se détournent parfois, les paupières suivent, une
  émotion s’attarde entre deux phrases et creuse des plis. La commande `humeur 5` montre
  chaque expression, de 1 (colère) à 7 (douleur) ; `humeur off` rend à chacun la sienne.
- La même option donne du poids aux manteaux, aux robes et aux jupes : ils traînent,
  dépassent à l’arrêt, s’écartent devant les jambes et prennent le vent. Les cheveux longs
  suivent la tête avec un peu de retard.
- **Environnement** règle l’herbe, les nuages, le ciel, le vent et **Charger les intérieurs** : on voit dans les maisons par leurs vitres, et leurs portes s’ouvrent sur la pièce, où l’on entre en marchant, sans chargement. La nuit, leur lumière sort par la porte ouverte et par les fenêtres. On s’y bat d’un côté à l’autre : les ennemis tirent par la porte ouverte et la passent pour vous suivre, grenades et roquettes aussi.

La commande `ombres 1024` fixe la résolution des ombres du soleil pour cette
session. Elle reste valable en passant une porte ou en chargeant une partie,
jusqu’au prochain choix d’ombres ou de profil. Les ombres du soleil portent à
douze cellules : la carte la plus lointaine se garde d’une image à l’autre. Dans une pièce sans vue sur
le dehors, le moteur libère la place des grandes cartes d’ombres.

**Échap** revient à la ligne que vous aviez ouverte. **R** rétablit
la rubrique affichée ou l’ensemble des réglages graphiques depuis le sommaire.
Pour ouvrir directement ces pages, utilisez `--menu affichage`, `--menu ecran`,
`--menu details`, `--menu eclairage`, `--menu image` ou `--menu environnement`.

### Écran

Dans **Écran**, activez la synchronisation verticale ou limitez les images par seconde.
**← →** parcourt les valeurs proposées. **Entrée** revient à **Libre** après 360.
Pour une autre limite, par exemple 58, indiquez `iFPSLimit=58` dans la section
`[Display]` de `Display.ini`. REngine accepte de 15 à 360, ou 0 pour **Libre**.
Le pilote et la synchronisation verticale peuvent imposer une cadence inférieure.

**Échelle 3D** réduit la définition du décor sans réduire les menus, les textes
ou le viseur. À 50 % sur un écran 1920 × 1080, la scène est calculée en
960 × 540. À 100 % le rendu garde sa définition native. La clé `iRenderScale`
accepte tout pourcentage entier de 50 à 100. Les captures et `--bench` utilisent
la même échelle que la fenêtre.

La ligne **Agrandissement** choisit la méthode : aucune, FSR 1 ou FSR 3. Dans la
console, `fsr 3 67` fait de même avec l’échelle en second.

**FSR 3** accumule plusieurs images décalées d’une fraction de pixel et retrouve
des détails absents de l’image réduite, comme un câble ou un treillis. Il remplace
l’anticrénelage temporel et reste utile à 100 %, où il n’agrandit plus. Il demande
une carte qui accepte ses formats, sans quoi le moteur se rabat sur FSR 1. Son
réglage est `bFSR3=1` dans le profil et l’emporte sur `bFSR1`. La génération
d’images n’est pas incluse. Le filtre vient de
[FidelityFX Super Resolution 3.1.4 d’AMD](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK),
porté en WGSL par [sp-fidelity](https://github.com/stevepryde/sp-fidelity), sous
licence MIT. La copie corrigée est dans [`vendor/sp-fidelity`](vendor/sp-fidelity/LISEZMOI.md).

Activez **FSR 1** pour agrandir la scène avec le filtre de contours EASU puis
le renforcement de netteté RCAS. Depuis 100 %, l’activation propose 67 %.
Si vous avez déjà réduit l’échelle, elle reste en place. Désactiver FSR revient
au filtrage bilinéaire. Repasser à 100 % coupe l’agrandissement, y compris si
`bFSR1=1` figure dans le profil. Le coût des deux passes dépend du GPU.
Le [portage WGSL](src/render/fsr.wgsl) reprend
[FidelityFX Super Resolution 1.0.2 d’AMD](https://github.com/GPUOpen-Effects/FidelityFX-FSR/tree/a21ffb8f6c13233ba336352bdff293894c706575)
sous licence MIT. La notice figure en tête du fichier.

La qualité des **textures** se règle en pleine partie. Les surfaces les plus
proches changent en premier, pendant que le jeu continue.
Le choix est le plus grand côté qu’une texture peut avoir près de vous :
**512**, **1K**, **2K** ou **4K**. Une texture plus petite reste telle quelle.
Presque toutes celles du jeu font 1024 points au plus, d’où **1K** au départ :
au-delà, la différence vient des packs. Les menus et les polices gardent leur taille. Dans
`[Display]`, `iTextureSize` vaut 512, 1024, 2048 ou 4096. L’ancien
`iTexMipMapSkip` est encore lu quand cette clé manque.

Le moteur garde toute la carte chargée, soit plus de cinq mille images. En 2K elles
demanderaient quinze gigaoctets de mémoire vidéo. Comme pour les modèles, la
taille diminue donc avec la distance : entière près de vous, puis deux fois plus
petite chaque fois que la distance double. Les textures prennent au plus la moitié
de la mémoire de la carte graphique. `iTextureMemoryMiB` fixe une autre limite, de
256 à 65536, et 0 rend le choix au moteur. Quand la place manque, ce sont les plus
lointaines qui rétrécissent d’abord. Sur une petite carte, les mêmes réglages
marchent, avec un peu moins de détail. `--memoire-video 4096` montre ce que verrait
une carte de 4 Gio.

Les gravats au bord des routes, que le jeu étire presque trois fois plus que le bitume,
reçoivent de près un grain plus fin tiré de leur propre image, quelle que soit la taille.

En montant manuellement la taille des textures à **2K** ou **4K** dans **Détails**,
vous pouvez installer des
**textures haute résolution** : 9,4 Go à télécharger et 14,3 Go sur le disque en
2K, 17,2 Go et 26,9 Go en 4K. Rien ne part sans votre accord. Le téléchargement se
fait pendant que vous jouez, son avancement s’affiche sur la ligne de l’option,
et les nouvelles textures arrivent sans relancer la partie. S’il est coupé, il
reprend au lancement suivant. Revenir à **1K** ou **512** pendant ce temps propose de
l’arrêter. Il passe par `curl`, livré avec Windows 10 et 11.
Ces textures sont celles du jeu, agrandies par **spooknik** dans
[FNV PBR](https://huggingface.co/datasets/spooknik/fnv-pbr), dont l’usage et le
partage sont permis en citant l’auteur, mais pas la vente. Elles ne sont pas
incluses dans le moteur. Pour les retirer, effacez leur dossier
`0 - FNV PBR` parmi vos packs.

Pour jouer avec un autre **pack de textures**, décompressez-le dans un dossier à lui
sous `Documents/My Games/FalloutNV/REngine/Packs`. Le moteur y prend les dossiers
`Textures` et `Meshes`, à la racine du pack ou un cran plus bas, et les fait
passer avant ceux du jeu, qui reste intact. Si deux packs refont le même
fichier, le dernier par ordre alphabétique gagne. Leur interface est ignorée, et
leurs archives `.bsa` ne sont pas lues. `--sans-packs` les met de côté le temps
d’une partie. Un pack appartient à ses auteurs : ne le joignez pas au moteur.

Dans la console, `textures 0` à `textures 3` choisissent une taille, et `textures`
seul dit combien d’images sont affinées autour de vous. Le cache distingue
le fond des détails de près. À réglage égal, la cible du décor peut changer
selon les intérieurs déjà en mémoire au moment de la relecture. Pour comparer
deux chargements au même endroit, attendez la fin de la relecture et comparez
aussi les sources DDS et le poids des images de plus de 1K dans le fond.
Le paysage lointain, les effets et les tenues peuvent dépasser la cible du
fond. Le poids des grandes images inclut leurs niveaux réduits et les tenues.
Il exclut les textures propres à l’eau et au ciel.
Les options `--screenshot` et `--bench`
attendent la mise en place des détails, jusqu’à 60 secondes.

`--play --bench 200` mesure d’abord le jeu et la préparation de l’interface,
puis le rendu hors écran du dernier état après une image d’échauffement.
La ligne `[Mesure] Scène` indique la taille du rendu 3D, l’échelle et la
taille de sortie. Comparez les trois avant de rapprocher deux mesures.
À 67 %, une sortie de 2560 × 1600 utilise une scène de 1715 × 1072.
Les deux séries sont chronométrées séparément côté processeur. Les durées
du rendu vont de la sélection à la soumission, qui peut bloquer dans le pilote.
À partir de la troisième image, une autre ligne mesure les intervalles entre
soumissions, attente comprise. Sur 200 images, elle décrit les 198 intervalles
après le remplissage de la file. Un p99 bien au-dessus de la médiane signale
des à-coups possibles. La moyenne et le débit de `[Main]` comprennent aussi
l’attente des deux dernières images. Le temps GPU seul reste inconnu.

La médiane fait la moyenne des deux durées centrales si leur nombre est pair.
Les p95 et p99 donnent les plus petites durées couvrant au moins 95 % et
99 % des images. Ils valent le maximum en dessous de 20 et 100 images
respectivement. `--bench 0` mesure une image.

Pour mesurer l’arrivée dans une zone ou le passage d’une porte en jeu, lancez
avec la variable d’environnement `FNV_CHRONO_CHARGEMENT=1`. Les trois temps de
`[Chrono]` partent du **même instant**, au début de la roulette ou du passage.
La préparation s’arrête au retour du chargement ou après la sauvegarde de porte.
Viennent ensuite le retour de la demande de présentation de la première image
et le rappel du pilote. Le rappel peut arriver tard. Ces durées ne s’additionnent
pas et ne donnent ni le temps GPU seul ni l’instant d’affichage sur la dalle.
Un menu opaque avant la première image annule la mesure.

Si le jeu s’arrête sur une erreur, une fenêtre dit laquelle, et le message reste dans
`Plantage.txt`, à côté des réglages.

**R** réinitialise uniquement la rubrique ouverte. En quittant la page, REngine
enregistre les changements dans `Audio.ini`, `Controls.ini` ou `Display.ini`, sous
`Documents/My Games/FalloutNV/REngine` du profil courant. Les réglages de départ
proviennent de l’installation quand ils existent. Les fichiers du jeu restent intacts.

Pour vérifier les cibles avec vos propres XML et polices, lancez
`cargo test --release -- --ignored installed_audio_menu installed_controls_menu installed_display_menu installed_graphics_links_and_arrows_fit_start_and_pause`.
Si nécessaire, indiquez le dossier `Data` dans la variable d’environnement
`FNV_DATA` avant le test.

### Nager

Dès que l’eau arrive au cou, on nage : **avant** va où l’on regarde, **Espace**
remonte, **Ctrl** descend, **Maj** accélère. En surface, on y reste tant qu’on ne
regarde pas franchement vers le bas ; **Espace** contre un ponton ou une berge hisse
hors de l’eau. L’arme se range d’elle-même et revient au sec. La tête sous l’eau, le
cadran O₂ du jeu se vide en 10 secondes, plus 2 par point d’Endurance, puis les
points de vie baissent. Ces durées et la vitesse de nage sont propres au moteur : le
plugin n’a pas gardé celles du jeu.

### Nuages en volume et relief des surfaces

Les nuages se règlent dans **Environnement** et le relief dans **Détails**.
Les commandes `nuages on|off` et `relief on|off` correspondent aux clés
`bVolumetricClouds` et `bSurfaceRelief` du profil.

En jeu, si les nuages en volume sont actifs, les modèles sous le niveau Élevé
et les textures en 512 ou 1K, le premier ciel apparaît en 512 × 512. Les ombres
gardent leur définition. Les 64 images suivantes reconstruisent le ciel en
2048 × 2048, puis 64 autres le font apparaître en fondu. La vignette automatique
peut utiliser l’aperçu. Les sauvegardes manuelles, F2, les captures en ligne
de commande et les mesures avec `--bench` gardent la pleine définition.

Pour demander le ciel complet dès la première image, lancez le jeu avec la
variable d’environnement `FNV_ESSAI_NUAGES=0`. Supprimez cette variable pour
retrouver le réglage par défaut.

**Nuages en volume** fait flotter de vrais cumulus au-dessus du désert. Ils prennent la
lumière du soleil, du couchant ou de la lune, et leur ombre glisse sur le sol. La météo du
jeu décide de la part du ciel couverte, et ses voiles d’altitude restent peints. Avec
`ciel original`, tout le ciel redevient celui du jeu.

**Relief des surfaces** accentue les creux à moins de 24 mètres. Le moteur déduit
la profondeur des cartes de normales et choisit où l’appliquer selon la matière et
la forme de la surface. Une paroi rocheuse et une cloison peuvent donc partager la
même texture. Sur la cloison, les détails d’éclairage restent visibles et les lignes
restent droites. Les couches de terrain conservent leur relief. Renommer une
texture ne change plus ce choix.

En 2560 × 1440 sur une RTX 5070 Ti portable, les nuages coûtent de 0,4 à 0,6 ms par image,
et le relief de 0,4 à 0,6 ms en regardant le sol de près.

La même option donne de l’épaisseur au **sable** et à la **terre** autour du joueur : de vraies bosses,
des rides de vent sur le sable fin, des mottes et des cailloux sur la terre. L’eau dépose du sable sur
les berges douces, monte et redescend dessus, et le laisse mouillé. Compter environ 0,9 ms par image
en 1920 × 1080 sur une RTX 5070 Ti Laptop. La marche et les ombres suivent toujours le sol du jeu.

### Qualité des modèles

La ligne **Qualité des modèles** dans **Détails** propose quatre paliers.
Les commandes `modeles 0` à `modeles 3` correspondent à la clé `iModelDetail`. Le changement se fait en jeu, sans recharger.

- **Moyenne** et **Élevée** arrondissent ce que le jeu dessine comme rond : fûts, tuyaux,
  pneus, visages.
- **Ultra** ajoute deux choses. Les arêtes vives des objets, des meubles, des armes et des
  bâtiments sont cassées par un biseau de deux millimètres à deux centimètres, qui accroche la
  lumière. Les rochers et les falaises sont redécoupés et taillés en éclats jusqu’à trente
  mètres. Les collisions restent celles du jeu : là où l’on marche, la pierre ne bouge que
  de quelques centimètres.

En 2560 × 1440 sur une RTX 5070 Ti portable, Ultra coûte de 0,3 à 0,7 ms par image de plus
qu’Élevée, et environ 120 Mo.

### Lancer de rayons

La ligne **Lancer de rayons** dans **Éclairage** propose quatre positions.
Les commandes `raytracing 0` à `raytracing 3` correspondent à la clé `iRayTracing`. Éteint par défaut, il demande une carte qui sait tracer des rayons
(RTX, Radeon RX 6000, Arc ou plus récente) et n’a été essayé que sur une RTX. Chaque niveau ajoute au précédent :

| Niveau | Ce que les rayons calculent | Goodsprings | Freeside, la nuit |
|---|---|---|---|
| Éteint | rien | 3,7 ms | 5,9 ms |
| Ombres | soleil, lune et lampes | 5,5 ms | 9,4 ms |
| Reflets | eau et matières polies, même hors de l’écran | non mesuré | 11,6 ms |
| Complet | lumière indirecte, un rayon par pixel à demi-taille | 7,7 ms | 14,5 ms |

Temps par image en 2560 × 1440, sans agrandissement, sur une RTX 5070 Ti portable.
L’herbe et les feuillages gardent leurs ombres d’avant : ils ploient au vent, ce que
la scène des rayons ne suit pas. Le premier passage à l’option compile ses shaders,
ce qui fige l’image environ trois secondes ; le pilote les garde ensuite.

## Sauvegarder et charger

**Continuer** reprend la partie la plus récente. **Charger** affiche les parties REngine
et New Vegas avec leur miniature, le personnage, le niveau, la durée et le lieu.
Parcourez la liste avec les flèches, les touches Page précédente et Page suivante ou
la molette. Validez avec Entrée ou un clic. Échap ferme la liste.

- **Échap → Sauvegarder la partie** crée un nouveau fichier après le réveil.
- **F5** remplace la sauvegarde rapide REngine. **F9** la recharge immédiatement.
- Le moteur garde **trois sauvegardes automatiques**. Il sauvegarde après un changement
  de zone par une porte, un voyage rapide, une attente ou un repos d'au moins une heure.
  Certains scripts le demandent aussi. Il relit et vérifie la nouvelle partie avant
  d'en remplacer une ancienne.
- Si la dernière sauvegarde automatique affichée ne se charge plus, **Continuer**
  propose les autres sauvegardes automatiques encore compatibles. Choisissez-en une
  ou appuyez sur Échap pour annuler.

Par défaut, le moteur cherche les `.fos` dans `Documents/My Games/FalloutNV/Saves`
du dossier personnel. Sous Linux, si le dossier `Data` appartient à une installation
Steam, **Charger** et **Continuer** lisent aussi les `.fos` de son profil Proton.
Les parties natives `.reng` restent dans le sous-dossier `REngine` du dossier habituel,
y compris `Rapide.reng`. Les noms `Auto.reng`, `Auto 2.reng` et `Auto 3.reng` désignent
les emplacements habituels. Leur numéro ne donne pas leur ordre. Une partie préexistante
sans numéro interne, même nommée `Auto.reng`, reste intacte. Le moteur choisit un autre
nom libre pour faire tourner ses trois sauvegardes automatiques. Pour reprendre la
dernière partie, choisissez **Continuer**. Utilisez `--save-dir` pour choisir un autre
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
donc encore se trouver dans le monde du jeu d'origine. Les objets et quêtes des DLC sont
lus, mais une partie enregistrée dans une zone de DLC ne s'importe pas. Les extensions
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
