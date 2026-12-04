# Coaching : suite après les annotations (V1)

V1 (livrée) : flèche, ligne, rectangle, triangle, cercle, trait libre, texte sur l'image (1.4.2), pointeur laser, 4 couleurs, annuler / effacer, dessins rattachés à l'instant, repères sur la timeline, envoi chez le joueur en mode Coach.

## V2 : commenter, pas seulement dessiner

Ordre proposé : du plus utile au moins utile pour une review.

1. **Notes sur la timeline**
   - Un commentaire écrit à un instant (« 14:32 — pas de vision avant d'avancer »), avec un repère sur la timeline et une liste dans le lecteur pour sauter d'une note à l'autre.
   - Côté joueur : un compteur « 3 nouvelles notes du coach » sur la miniature et un état lu / non lu.
   - Technique : nouvelle forme `Note { text }` (texte limité à 500 caractères, vérifié comme les autres formes), qui passe par le même `Annotate`. Aucun nouveau message réseau.
2. ~~**Texte sur l'image**~~ : livré en 1.4.2 (`Shape::Text`).
3. **Surligneur**
   - Trait large semi-transparent, pour entourer une zone de la minimap ou une lane.
   - Technique : `Shape::Pen` avec une épaisseur, ou une variante dédiée.
4. **Marqueurs de vision**
   - Icônes de ward et de ward de contrôle à poser sur la minimap.
   - Technique : `Shape::Icon { kind, at }`, avec des icônes dessinées en vectoriel (pas d'images de Riot).
5. **Partage d'une review**
   - Exporter une vidéo avec ses annotations incrustées : FFmpeg `overlay` d'images PNG générées par moment.
   - Utile pour Discord ou YouTube.

Compatibilité : les nouvelles formes arrivent comme de nouvelles variantes de `Shape`. Un joueur en V1 refuse une forme inconnue (« Message illisible »), et le coach lui affiche « mets Capture Lite à jour ». Rien d'autre à prévoir.

## Regarder ensemble en direct (livré en 1.5.0)

But : le coach et le joueur regardent la même vidéo en même temps pendant un appel vocal (Discord), et chacun voit les gestes de l'autre.

**Ce qui est synchronisé :**

- vidéo ouverte, lecture / pause, position ;
- pointeur laser et curseur de l'autre, affichés en temps réel ;
- dessins (déjà gérés par la V1, à diffuser tout de suite à l'autre).

**Technique :**

- **Canal (tel que livré).** Coach → joueur : une requête `Request::Live { m }` par message. Joueur → coach : un flux QUIC unidirectionnel par message. Messages `LiveMsg` : `Start`, `Accepted`, `Refused`, `State { seq, at, paused, hb }` (au plus ~8 par seconde, rappel du coach toutes les 2 s en lecture), `Pointer { seq, p, laser }` (20 par seconde au maximum), `Annot` / `Unannot` (dessins du joueur), `Stop`. Les numéros `seq` écartent les messages arrivés dans le désordre.
- **Relation à iroh.** La connexion existe déjà, rien à changer côté iroh.
- **Horloge.** Celui qui agit envoie la position ; l'autre se recale si l'écart dépasse 0,3 s. Pas d'horloge partagée.
- **Côté joueur.** Le joueur lit son fichier en local ; le coach lit à travers le proxy. Le coach peut donc charger plus lentement : la lecture démarre quand les deux ont signalé « prêt ».
- **Qui pilote.** Les deux pilotent en même temps, sans demande ni bouton « Prendre la main » : le joueur peut mettre en pause, avancer ou dessiner quand il veut.
  - **Conflits.** Le coach a toujours la priorité. Si les deux agissent presque en même temps (moins de 1 s d'écart), l'action du coach l'emporte et celle du joueur est annulée chez les deux.
  - **Règle technique.** Chaque action porte son auteur et un numéro croissant. Une action du joueur qui arrive juste après une action du coach est ignorée.
  - **Dessins et laser.** Pas de conflit : ils s'additionnent.
- **Interface.**
  - Bouton « Regarder ensemble » sur une vidéo distante, puis demande chez le joueur avec Accepter / Refuser.
  - Bandeau « En direct avec X » et curseur de l'autre affiché avec son nom.

**Hors sujet pour cette étape :** la voix dans l'app (Discord le fait déjà) et le partage d'écran.

## Plus tard

- **Qualité réduite pour le coach.** Transcodage NVENC à la volée chez le joueur quand son upload est trop faible.
- **Relais auto-hébergé.** Un `iroh-relay` à nous, si les relais publics sont trop lents.
- **Plusieurs joueurs par coach.** Une vue « équipe » avec les dernières parties de chacun.
