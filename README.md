# Capture Lite

Une version minimaliste d'Insights Capture en Rust, avec une interface façon macOS.

## Ce que fait l'app

| Fonction | Détail |
| --- | --- |
| Replay buffer | Capture l'écran en continu et garde les N dernières secondes (30 s par défaut) |
| Sauvegarder le replay | **F8** (raccourci global, fonctionne en jeu) |
| Enregistrement complet | **F9** pour démarrer ou arrêter (en parallèle du buffer, une seule capture) |
| Buffer on/off | **F10** |
| Bibliothèque | Filtres, recherche, favoris, renommage, corbeille, suppression définitive |
| Clips | Découpe début/fin sans ré-encodage |
| Paramètres | Qualité (Basse 720p30, Standard 720p60, Haute 1080p60, Personnalisée), encodeur, écran, audio, raccourcis, dossier |

## Comment ça marche

- Un seul processus **FFmpeg** capture l'écran (Desktop Duplication `ddagrab`, ou GDI) et écrit des segments MPEG-TS de 2 s avec une image clé par seconde.
- Pour un replay, l'app assemble les derniers segments avec `-c copy` (instantané, sans ré-encodage). Pour un enregistrement, elle assemble tous les segments depuis le démarrage.
- L'encodeur est choisi automatiquement : NVENC, puis AMF, puis Quick Sync, puis x264. Chaque encodeur est testé réellement avant d'être retenu.
- Les données sont dans une base SQLite (`%APPDATA%\CaptureLite\db.sqlite3`), sur un sous-ensemble du schéma d'origine : `video`, `video_favorited_at`, `video_recycled_at`, `video_clip`, `setting`.
- FFmpeg est rattaché à un Job Object Windows : il s'arrête avec l'app, même en cas de plantage.

FFmpeg est cherché dans cet ordre : chemin indiqué dans les paramètres, à côté de l'exe, dans le `PATH`, puis la copie fournie avec Insights Capture.

## Compiler

```powershell
cargo build --release
```

Si l'édition de liens échoue avec `LNK1104` parce que le chemin est trop long, définis un dossier cible plus court avant de compiler, par exemple `$env:CARGO_TARGET_DIR="C:\t"`.

## Hors périmètre (volontairement)

Shards/bounties, overlays en jeu, événements de jeu (Overwolf), upload et YouTube, comptes, pubs, fusion de vidéos.

## v2 — nouveautés

- **Interface façon macOS** (barre latérale, grille par jour, réglages en listes groupées, thème clair/sombre/auto).
- **Lecteur intégré** : lecture avec son, barre de progression, volume, plein écran (F / double-clic), Espace, ←/→ ±5 s, découpe de clip (barre jaune).
- **Audio** : son du système (loopback WASAPI) + micro, choix des périphériques et volumes, mixés dans la vidéo.
- **Enregistrement automatique des parties** : démarre quand `League of Legends.exe` se lance (écran de chargement), s'arrête à la fin. Autres jeux activables dans Réglages.
- **Moments forts LoL** : pendant la partie, l'app lit la Live Client Data API locale (`https://127.0.0.1:2999`) et enregistre kills, morts, assists, multikills, dragons, barons… Ils apparaissent en points de couleur sur la timeline, en pastilles cliquables sous la vidéo (saut 3 s avant), et en K/D/A sur les miniatures. Fonctionne pour les replays, enregistrements et clips.
- **Suppression automatique** : limite d'espace (les plus anciennes d'abord), âge maximum, vidage de la corbeille. Les favoris ne sont jamais supprimés.
- **Publication YouTube** : bouton YouTube dans le lecteur (titre, description, visibilité). Envoi en arrière-plan, lien copié à la fin.

### Configurer YouTube (une seule fois)

1. https://console.cloud.google.com → créer un projet.
2. « API et services » → Bibliothèque → activer **YouTube Data API v3**.
3. « Écran de consentement OAuth » → type Externe, ajouter ton adresse Google dans **Utilisateurs test**.
4. « Identifiants » → Créer → **ID client OAuth** → type **Application de bureau**.
5. Coller l'ID client et le code secret dans Réglages › YouTube, puis « Se connecter ».

Tant que le projet Google n'est pas vérifié, les vidéos envoyées via l'API peuvent être forcées en privé par YouTube (limitation de Google), et le quota gratuit permet ~6 envois par jour.
