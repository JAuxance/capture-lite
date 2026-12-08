<div align="center">

# Lookout

**Enregistreur de parties léger pour Windows, écrit en Rust.**

Enregistrement automatique des parties, capture 100 % GPU, bibliothèque de vidéos, clips et moments forts League of Legends.

[![Dernière version](https://img.shields.io/github/v/release/JAuxance/capture-lite?label=version)](https://github.com/JAuxance/capture-lite/releases/latest)
[![Licence MIT](https://img.shields.io/badge/licence-MIT-blue)](LICENSE)
![Windows 10/11](https://img.shields.io/badge/Windows-10%20%7C%2011-0078D6)
![Rust](https://img.shields.io/badge/Rust-2021-DEA584)

[Télécharger](https://github.com/JAuxance/capture-lite/releases/latest) · [Fonctionnalités](#fonctionnalités) · [Compiler](#compiler-depuis-les-sources) · [Architecture](#architecture)

</div>

---

## Fonctionnalités

| | |
| --- | --- |
| **Enregistrement automatique** | Démarre au lancement d'une partie et s'arrête à la fin : League of Legends, VALORANT, Counter-Strike 2, Fortnite, Rocket League, Apex Legends (au choix dans les réglages). |
| **En arrière-plan** | Fermer la fenêtre la range dans la zone de notification : l'app continue d'enregistrer les parties. Pendant une partie, la fenêtre se cache, puis revient à la fin sur la vidéo enregistrée. Une seule instance tourne à la fois : relancer l'app depuis un raccourci réaffiche la fenêtre existante. |
| **Enregistrement manuel** | **F9** (raccourci global, fonctionne en jeu) pour démarrer ou arrêter. |
| **Clip instantané** | **F8** pendant un enregistrement : les 30 dernières secondes partent en Replay, l'enregistrement continue. |
| **Capture 100 % GPU** | Avec une carte NVIDIA, les images de l'écran vont directement de la Desktop Duplication à NVENC, sans passer par le processeur. |
| **Résistant à l'alt-tab** | Quand Windows retire l'accès à l'écran (jeu en plein écran exclusif, écran de chargement, UAC), la capture repart en une seconde dans la même vidéo. |
| **Son** | Son du système (loopback WASAPI) et micro, avec choix des périphériques, volumes et réduction de bruit par IA intégrée (enlève aussi les clics du clavier), mixés dans la vidéo. Le son de certaines applis (Spotify, Discord…) peut être exclu de l'enregistrement, sans les couper chez toi (Windows 10 2004+). |
| **Moments forts LoL** | Kills, morts, assists, multikills, dragons, barons… lus en direct via l'API locale du jeu, affichés sur la timeline et en K/D/A sur les miniatures. |
| **Assistant LoL** (désactivé par défaut) | Bip de rappel de la minimap, timers des inhibiteurs et tourelles du Nexus sur la minimap, panneau des sorts d'invocateur ennemis (clic, ou lecture des signalements dans le chat par l'OCR de Windows). Rien n'est lu dans la mémoire du jeu ni tapé à sa place. Si LoL n'est pas en fenêtré sans bordure, les réglages le signalent ; Lookout ne change la config du jeu (ou n'installe un pack de langue Windows) que sur un clic. |
| **Titres automatiques** | Champion, K/D/A, meilleur multikill et résultat de la partie. |
| **Bibliothèque** | Filtres par type et par jeu, recherche, favoris, renommage, corbeille. |
| **Lecteur intégré** | Lecture avec son, plein écran, saut vers chaque moment fort. Sauts en ~0,2 s, aperçu instantané en glissant sur la timeline, image par image (`,` `.`), ← → 5 s, Maj + ← → 1 s. |
| **Clips** | Découpe début/fin sans ré-encodage. |
| **Export Discord** | Réencode la vidéo (ou la sélection) pour tenir dans 10 ou 20 Mo et la copie dans le presse-papiers : Ctrl+V dans Discord. |
| **Revue des morts** | « Revoir mes morts » enchaîne chaque mort (20 s avant, pause 3 s après) ; la cause se choisit en un clic. |
| **Annotations** | Flèches, lignes, rectangles, triangles, cercles, traits libres, texte et pointeur laser dessinés sur la vidéo, rattachés à l'instant et repérés sur la timeline. |
| **Publication YouTube** | Envoi en arrière-plan depuis le lecteur, avec titre, description et visibilité. |
| **HEVC et allègement** | Enregistrement en HEVC (≈ 35 % plus léger, si la carte le permet). Les vidéos non favorites peuvent être réencodées en HEVC après N jours, hors partie, en vérifiant la vidéo obtenue avant de remplacer l'originale. |
| **Ménage automatique** | Limite d'espace, âge maximum, vidage de la corbeille. Les favoris ne sont jamais supprimés. |
| **Mode Coach** | Un coach regarde les vidéos d'un joueur depuis son propre Lookout, à distance, sans serveur de stockage. Le joueur donne un code et accepte chaque nouveau coach. **Regarder ensemble** synchronise lecture, curseurs et dessins en direct. Synthèse et devoir en fin d'analyse, demandes de review (le coach est prévenu tout de suite), fiche du joueur, et vidéos téléchargées à l'avance pour analyser hors ligne. |
| **Mises à jour** | Automatiques et signées : téléchargées dès leur sortie, installées hors partie, avec une fenêtre qui explique la fermeture de l'app. |

## Installation

1. Télécharge `Lookout-Setup.exe` depuis la [dernière release](https://github.com/JAuxance/capture-lite/releases/latest).
2. Lance-le : l'installation se fait pour l'utilisateur courant, sans droits administrateur, dans `%LOCALAPPDATA%\Programs\Lookout`.

FFmpeg est fourni avec l'installeur. Le binaire n'est pas signé : Windows SmartScreen peut demander une confirmation au premier lancement (« Informations complémentaires » puis « Exécuter quand même »).

**Configuration requise :** Windows 10 ou 11 64 bits. Un GPU NVIDIA (NVENC), AMD (AMF) ou Intel (Quick Sync) est recommandé. Sans GPU compatible, l'encodage se fait au processeur (x264).

## Utilisation

| Action | Comment |
| --- | --- |
| Démarrer / arrêter un enregistrement | **F9** (modifiable dans Réglages › Raccourcis) |
| Enregistrer une partie | Automatique dès que le jeu est détecté |
| Rouvrir la fenêtre | Clic sur l'icône Lookout dans la zone de notification |
| Quitter vraiment | Clic droit sur l'icône › Quitter |
| Lecture / pause | Espace |
| Avancer / reculer de 5 s | → / ← |
| Plein écran | F ou double-clic |
| Créer un clip | Bouton ciseaux dans le lecteur, puis bornes jaunes sur la timeline |
| Sauvegarder les 30 dernières secondes | **F8** pendant un enregistrement (Réglages › Raccourcis) |

Les vidéos sont enregistrées par défaut dans `Vidéos\Lookout`. Ces deux comportements se désactivent dans Réglages › Général : « Fermer réduit dans la zone de notification » et « Cacher pendant les parties ».

### Qualité

| Préréglage | Capture via le processeur | Capture 100 % GPU (NVIDIA) |
| --- | --- | --- |
| Basse | 720p · 30 i/s · 5,3 Mb/s | Résolution de l'écran, débit ajusté |
| Standard | 720p · 60 i/s · 8 Mb/s | Résolution de l'écran, débit ajusté |
| Haute | 1080p · 60 i/s · 15 Mb/s | Résolution de l'écran, débit ajusté |
| Personnalisée | Hauteur, i/s et débit au choix | Débit ajusté à partir du réglage |

En capture GPU, la vidéo garde la résolution native de l'écran (le redimensionnement sur GPU n'est pas disponible avec FFmpeg). Le débit est augmenté en proportion pour une qualité comparable (environ 19 Mb/s en 1440p pour le préréglage Standard). Le réglage exact est affiché sous la section Vidéo.

### Publication YouTube (facultatif)

L'envoi utilise ton propre projet Google, aucune clé n'est fournie avec l'app.

1. Sur [console.cloud.google.com](https://console.cloud.google.com), crée un projet et active **YouTube Data API v3**.
2. Dans « Écran de consentement OAuth », choisis le type Externe et ajoute ton adresse dans **Utilisateurs test**.
3. Dans « Identifiants », crée un **ID client OAuth** de type **Application de bureau**.
4. Colle l'ID client et le code secret dans Réglages › YouTube, puis « Se connecter ».

Tant que le projet Google n'est pas vérifié, YouTube peut forcer les vidéos envoyées en privé, et le quota gratuit permet environ six envois par jour.

## Mode Coach

Le coach regarde les vidéos stockées sur le PC du joueur, en lecture seule et sans serveur de stockage : en direct, ou après les avoir téléchargées à l'avance pour analyser hors ligne.

**Côté joueur.** Les coachs qui te suivent apparaissent dans la barre latérale, section **Mes coachs** (point vert : il regarde tes vidéos en ce moment).

1. Dans Réglages › Coaching, activer **Autoriser un coach à voir mes vidéos**.
2. Cliquer sur **Copier** et envoyer le code au coach.
3. Quand le coach se connecte, une fenêtre propose **Refuser**, **Cette fois** ou **Toujours accepter**. Pendant une partie, la demande attend que la fenêtre soit de nouveau affichée.
4. Les coachs connectés et ceux toujours acceptés apparaissent dans Réglages › Coaching : **Déconnecter** ou **Retirer**. **Changer** crée un nouveau code : l'ancien et toutes les autorisations ne valent plus.

**Côté coach.**

1. Dans la barre latérale, cliquer sur **Suivre un joueur**, puis coller le code.
2. Une fois le joueur d'accord, sa bibliothèque s'affiche (miniatures, titres, K/D/A, moments forts) et les vidéos se lisent comme en local, avec déplacement dans la timeline.
3. Le joueur reste dans la barre latérale pour se reconnecter en un clic. Clic droit, puis **Oublier**, pour le retirer.

**Annotations.** Dans le lecteur, **D** (ou le crayon) met la vidéo en pause et ouvre la barre de dessin :

- **outils** : flèche (1), ligne (2), rectangle (3), triangle (4), cercle (5), trait libre (6), texte (7 : clique où écrire, Entrée pour valider) et pointeur laser (8), qui ne laisse pas de trace ;
- **couleurs** : rouge, vert, jaune, blanc ;
- **Ctrl+Z** annule, **Suppr** efface le moment affiché, **Échap** ou **D** quitte.

Les dessins restent attachés à leur instant : ils réapparaissent pendant ~2,5 s quand la lecture passe dessus, et un repère sur la timeline permet d'y revenir pile. Les dessins d'un coach sont enregistrés sur le PC du joueur, qui les voit dans son propre lecteur. Le joueur peut effacer n'importe quelle annotation ; le coach n'efface que les siennes.

**Analyse terminée.** Le coach clique **Analyse terminée** : jusqu'à 3 points clés (instants de la vidéo) et un devoir. Le joueur voit une pastille verte « Analysée · *coach* » sur la miniature, une carte « Analyse de *coach* » dans le panneau (points clés cliquables, devoir, case **Lu**) et une notification. À l'analyse suivante, le coach indique si le devoir précédent a été tenu.

**Demande de review.** Le joueur clique **Demander une review** sur une vidéo : une question et jusqu'à 5 moments. Le coach voit une main sur la miniature et le filtre **À analyser**. Les coachs choisis sont prévenus tout de suite (ou dès que leur Lookout s'ouvre) : un message, et une pastille sur le joueur dans leur barre latérale. La demande se ferme quand un coach termine l'analyse.

**Fiche du joueur.** Côté coach : dernier devoir (tenu ou non), historique des analyses et causes de ses morts.

**Hors ligne.** Le coach télécharge à l'avance, dans l'ordre : les demandes de review, les vidéos choisies (**Télécharger**), puis, si l'option est active, les parties récentes pas encore analysées. Les téléchargements se mettent en pause pendant les parties du joueur et respectent une place maximale (Réglages › Coach : vidéos hors ligne). Joueur hors ligne : la dernière bibliothèque reste affichée, les vidéos téléchargées se lisent, et annotations et analyses partent à la reconnexion. Dans la barre latérale, une pastille sur chaque joueur suivi compte ses demandes de review en attente.

**Pendant une partie.** Le coach peut continuer à regarder : le joueur lit seulement des fichiers sur le disque et les envoie, ce qui coûte très peu au jeu. Seul le débit montant est utilisé (environ 19 Mb/s en 1440p). Avec une petite connexion, **Mettre en pause pendant mes parties** (Réglages › Coaching) suspend la lecture le temps de la partie.

**Regarder ensemble.** Pendant un appel (Discord…), le coach ouvre une vidéo du joueur et clique sur **Regarder ensemble**. Le joueur reçoit la proposition ; s'il accepte, la vidéo s'ouvre chez lui et les deux voient la même image en même temps :

- chacun peut mettre en pause, se déplacer ou avancer image par image, l'autre suit en moins d'une seconde ;
- le curseur de l'autre s'affiche avec son nom, son pointeur laser aussi ;
- les dessins de chacun apparaissent tout de suite chez l'autre ;
- si les deux agissent au même moment, le coach garde la main ;
- **Quitter**, dans la barre du lecteur, arrête pour les deux. Les deux doivent être en 1.5.0 ou plus.

**Conditions.**

- Le PC du joueur doit être allumé, avec Lookout ouvert (la zone de notification suffit).
- La lecture demande au joueur un débit montant au moins égal à celui de la vidéo, environ 19 Mb/s en 1440p avec les réglages par défaut. En dessous, la lecture fait des pauses de chargement.
- Le Pare-feu Windows peut demander d'autoriser Lookout au premier usage.

**Fonctionnement.**

- **Connexion** : pair à pair avec [iroh](https://iroh.computer) (QUIC chiffré, identités ed25519, traversée des box). Si la connexion directe échoue, elle passe par les relais publics de n0. Le code du joueur est sa clé publique, et la clé privée reste dans `%APPDATA%\Lookout\identity.key`.
- **Ce que le coach peut demander** : la liste des vidéos hors corbeille (sans chemins locaux), leurs miniatures et des plages d'octets de ces vidéos, désignées par leur identifiant. Jamais un chemin de fichier. Écritures possibles : ses propres annotations (500 par vidéo), son analyse avec ses points clés et son devoir, et son avis sur ses propres devoirs. Tout est vérifié, et l'auteur est fixé par le joueur d'après l'identité de la connexion. Couper le mode Coach coupe aussitôt tous les accès.
- **Ce que le coach vérifie** : tout ce qui vient du joueur (identifiants, noms, textes, tailles) est contrôlé avant d'être affiché ou écrit sur son disque, et FFmpeg n'ouvre ces vidéos qu'en MP4 sur HTTP.
- **Lecture côté coach** : un petit serveur HTTP local (`127.0.0.1`, jeton aléatoire) traduit les requêtes `Range` du lecteur FFmpeg en lectures chez le joueur, par blocs de 1 Mio gardés en mémoire avec préchargement.
- **Cache** : miniatures, dernière bibliothèque et vidéos téléchargées sont dans `%LOCALAPPDATA%\Lookout\remote`, un dossier par joueur. **Oublier** un joueur efface son dossier ; **Vider le cache** efface tout.

## Architecture

```
src/
├── main.rs        démarrage, tâches de fond (surveillance, détection des jeux, ménage)
├── app.rs         interface egui : bibliothèque, lecteur, réglages
├── app/coach.rs   interface du mode Coach
├── app/draw.rs    outils d'annotation du lecteur
├── app/notes_panel.rs, coaching.rs, inbox.rs, export.rs
│                  revue des morts, analyses et demandes de review, relève hors ligne, export Discord
├── notes.rs       morts passées en revue, points clés, questions de review, validation
├── slim.rs        allègement des vieilles vidéos (HEVC)
├── discord.rs, clipboard.rs   export Discord, copie de fichier dans le presse-papiers
├── annotate.rs    formes, validation et dessin des annotations
├── recorder.rs    moteur de capture : processus FFmpeg, segments, enregistrements, relances
├── ffmpeg.rs      détection de FFmpeg et des encodeurs, assemblage, découpe, miniatures
├── audio.rs       capture WASAPI (cpal) vers des tubes nommés lus par FFmpeg
├── appsound.rs    son par appli (process loopback WASAPI) pour exclure des applis
├── games.rs       détection des jeux par nom de processus
├── lol.rs         événements de partie (Live Client Data API, 127.0.0.1:2999)
├── titles.rs      titres automatiques
├── player.rs      lecteur vidéo intégré
├── db.rs          base SQLite (vidéos, favoris, corbeille, clips, réglages)
├── updater.rs     mises à jour via les GitHub Releases
├── signing.rs     signature Ed25519 des mises à jour
├── remote/        mode Coach : identité, protocole (mod), joueur (host), coach (client), proxy de lecture (proxy), hors ligne (offline)
├── window.rs      icône de la zone de notification, fenêtre cachée / réaffichée
├── single.rs      une seule instance (mutex nommé, la 2e réaffiche la 1re)
└── youtube.rs     OAuth et envoi YouTube
installer/         installeur / désinstalleur autonome (app + FFmpeg compressés dedans)
scripts/           script de publication d'une version
```

**Capture.** Un seul processus FFmpeg capture l'écran (Desktop Duplication `ddagrab`, ou GDI) et le son, et écrit des segments MPEG-TS de 2 s avec une image clé par seconde. Un enregistrement assemble ensuite ses segments bout à bout avec `-c copy`, sans ré-encodage : la sauvegarde est quasi instantanée.

**Perte de l'écran.** `ddagrab` s'arrête quand Windows retire l'accès à l'écran (`DXGI_ERROR_ACCESS_LOST`). Le journal de FFmpeg est surveillé : la capture est relancée aussitôt en continuant la numérotation des segments, et l'enregistrement en cours couvre les deux processus.

**Encodeur.** Choix automatique dans l'ordre NVENC, AMF, Quick Sync, puis x264. Chaque encodeur est réellement testé avant d'être retenu.

**Robustesse.** FFmpeg est rattaché à un Job Object Windows : il s'arrête avec l'app, même en cas de plantage. Un enregistrement en cours est finalisé à la fermeture.

**Données.** Réglages et bibliothèque dans `%APPDATA%\Lookout\db.sqlite3`. Segments temporaires et journal de capture (`capture.log`) dans `%LOCALAPPDATA%\Lookout`.

## Mises à jour

Au démarrage puis toutes les 6 heures (désactivable dans Réglages › Mises à jour), l'app consulte la dernière release de ce dépôt. Quand une version plus récente sort :

1. l'app vérifie la signature Ed25519 (`Lookout-Setup.exe.sig`) de la version et de l'empreinte SHA-256, faite avec une clé privée qui ne quitte pas le PC de publication ; une version non signée est ignorée. L'installeur est ensuite téléchargé et son empreinte comparée, puis vérifiée de nouveau juste avant le lancement ;
2. l'installation attend que le joueur ne soit ni en partie ni en enregistrement ;
3. si la fenêtre est ouverte, un bandeau prévient 20 secondes avant (« Installer maintenant » ou « Plus tard », qui repousse de 2 heures) ; si l'app est dans la zone de notification ou réduite, elle s'installe directement ;
4. l'app finalise la capture, lance l'installeur en mode `--update` et se ferme ;
5. l'installeur affiche une petite fenêtre « Mise à jour de Lookout » pendant la copie, relance Lookout et se ferme. Au redémarrage, un message confirme la nouvelle version.

Avec les mises à jour automatiques désactivées, « Installer » dans les réglages fait la même chose sans compte à rebours.

Seuls les fichiers servis par les releases de ce dépôt sont acceptés.

## Compiler depuis les sources

Prérequis : [Rust](https://rustup.rs) (toolchain MSVC) et les Build Tools de Visual Studio.

```powershell
git clone https://github.com/JAuxance/capture-lite.git
cd capture-lite
cargo build --release
cargo test --release
```

L'app cherche FFmpeg dans cet ordre : chemin indiqué dans les réglages, à côté de l'exécutable, puis dans le `PATH`. La build [essentials de gyan.dev](https://www.gyan.dev/ffmpeg/builds/) convient.

Si l'édition de liens échoue avec `LNK1104` parce que le chemin est trop long, définis un dossier cible plus court : `$env:CARGO_TARGET_DIR = "C:\t"`.

### Installeur

L'installeur embarque `Lookout.exe`, `ffmpeg.exe` et `LICENCES.txt` depuis `installer/payload/` (les `.exe` ne sont pas versionnés) :

```powershell
copy C:\t\release\lookout.exe installer\payload\Lookout.exe
copy <chemin>\ffmpeg.exe installer\payload\ffmpeg.exe
cd installer
cargo build --release
```

Options : `--silent` (installation sans fenêtre), `--update` (mise à jour lancée par l'app), `--uninstall`.

### Publier une version

```powershell
.\scripts\release.ps1 -Version 1.2.0
```

Le script met à jour les numéros de version, lance les tests, compile l'app et l'installeur, calcule l'empreinte SHA-256, la signe, commite, crée le tag et publie la release GitHub avec [`gh`](https://cli.github.com). Les installations existantes la proposent ensuite d'elles-mêmes.

La clé de signature est lue dans `%USERPROFILE%\capture-lite-security\update-signing.key` (ou `CL_UPDATE_KEY`). Elle n'est jamais versionnée ; sans elle, les installations en 1.6.0 et plus n'acceptent plus de mise à jour.

## Confidentialité

Lookout ne collecte rien. Les seules connexions réseau sont :

- l'API locale de League of Legends (`127.0.0.1`), pendant une partie ;
- l'API GitHub, pour les mises à jour (désactivable) ;
- Google / YouTube, uniquement si tu connectes un compte ;
- Data Dragon (images publiques de Riot), pour les portraits et icônes de l'assistant LoL ;
- le site de stats choisi, pour afficher son logo ;
- en mode Coach seulement : les relais et l'annuaire de n0 (iroh) et la connexion chiffrée avec le coach ou le joueur.

## Licence

Code source sous licence [MIT](LICENSE).

L'installeur distribue [FFmpeg](https://ffmpeg.org) (build essentials de gyan.dev) sous licence GNU GPL v3, comme programme séparé et non modifié. Voir [`installer/payload/LICENCES.txt`](installer/payload/LICENCES.txt). Le modèle de réduction de bruit RNNoise intégré (`sh.rnnn`, [rnnoise-models](https://github.com/GregorR/rnnoise-models)) n'est pas soumis au droit d'auteur (domaine public).

League of Legends est une marque de Riot Games, Inc. Ce projet n'est affilié ni à Riot Games ni aux éditeurs des autres jeux cités.
