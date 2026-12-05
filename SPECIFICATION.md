# Spécification de NetworkRepacker

## Objectif et périmètre

Application graphique Windows en Rust et egui, avec les vues Exporter, Restaurer et Transferts. Elle exporte un dossier vers un stockage compatible S3 et le restaure depuis une seule URL HTTPS publique, sans archive locale complète. La charge de référence est d’environ 200 Go et combine une arborescence profonde, des milliers de fichiers de moins de 10 Ko et plusieurs fichiers de plus de 20 Go. Le transport BitTorrent, ses seeders et leur stockage feront l’objet d’une spécification dédiée. Le format du manifeste et des blocs reste indépendant du transport.

## Flux et blocs

Le scan fixe un ordre stable. Les fichiers ordinaires forment un flux logique continu lu depuis les sources. L’index mémorise les chemins relatifs, offsets et tailles sur 64 bits. Les dossiers et fichiers vides figurent dans l’index sans occuper d’octets. Les liens symboliques, jonctions et permissions spécifiques sont hors périmètre et signalés au scan.

Le découpage intervient avant compression, à intervalles fixes de 64 Mio par défaut, indépendamment des frontières de fichiers. Seul le dernier bloc peut être plus court. Un fichier de 20 Gio équivaut à 320 blocs de 64 Mio. Plusieurs blocs d’un même fichier peuvent avancer en parallèle et être rejoués individuellement. Des milliers de petits fichiers peuvent partager un même objet S3.

Chaque bloc donne un objet. Il contient une trame zstd indépendante, au niveau 12 par défaut, ou les octets bruts si la compression ne réduit pas la taille. La taille de découpage et le niveau restent fixes pour la session.

## Manifeste et accès public

Chaque export a un préfixe unique. Le manifeste versionné `manifest.json` est publié en dernier et contient les deux index dans la première version. Il indique la version du format et l’identifiant de l’export. L’index d’arborescence contient les chemins relatifs, dossiers vides, tailles et offsets des fichiers ainsi qu’une date de modification facultative. L’index des blocs contient un identifiant stable, un chemin relatif à l’URL du manifeste, l’offset et la longueur décompressés, la longueur stockée, le codec et le SHA-256 des octets stockés.

Le destinataire accède au manifeste et aux blocs sans identifiants S3. L’application réutilise l’accès public configuré côté stockage ou distribution HTTPS et le vérifie avant de signaler que le lien est prêt. Le descripteur de session reste privé.

## Export et reprise

1. L’utilisateur choisit un dossier et un profil S3, saisit un préfixe puis lance l’envoi. Le profil contient le serveur, le bucket et les paramètres de connexion. Les deux clés sont conservées dans le Gestionnaire d’identifiants Windows.
2. Le descripteur privé sur S3 conserve l’identifiant, l’inventaire, l’ordre et les réglages. Une référence locale relie la session, le profil et le dossier source.
3. Les petites entrées sont ouvertes et lues au fil de l’assemblage des blocs. Chaque bloc est envoyé par PUT complet, avec longueurs, codec et empreinte en métadonnées. Le parallélisme et le nombre de blocs en mémoire sont bornés.
4. À la reprise, S3 fait foi. Après relecture du descripteur, les objets complets dont les métadonnées correspondent à la session sont réutilisés, même si la confirmation du PUT a été perdue. Les autres sont renvoyés. Si la référence locale manque, l’utilisateur retrouve la session avec son profil et resélectionne la source.
5. Quand tous les objets sont validés, l’application publie le manifeste puis propose Copier le lien après vérification de l’accès public. Après un arrêt à cette étape, elle vérifie si le manifeste existe déjà. Les objets publiés restent sous leur préfixe d’origine.

La source doit rester intacte pendant toute la session. Le scan relève tailles et dates de modification, l’application les compare autour de la lecture et revérifie l’inventaire à la reprise. Un ajout, une disparition ou un changement détecté arrête l’export, indique le chemin et empêche la publication. Une modification indétectable par ces contrôles peut passer. Aucun instantané ni hachage systématique de la source n’est exigé.

## Restauration et reprise

1. L’utilisateur fournit l’URL et choisit une destination. Avant toute écriture, valider tailles, plages et chemins, noms incompatibles avec Windows, collisions de casse, chemins hors destination et conflits avec l’existant.
2. Créer les fichiers partiels au fur et à mesure. Les gros fichiers partiels prennent leur taille finale logique pour permettre les écritures à des offsets différents. La réservation physique préalable est facultative. Borner le nombre de fichiers ouverts.
3. Télécharger les objets en parallèle, par GET complet sans Range ni réponse 206. Décompresser en streaming et écrire chaque intersection entre un bloc et un fichier à l’offset correspondant. Vérifier le SHA-256 des octets reçus et la longueur décompressée. Un bloc incomplet ou corrompu doit être rejoué.
4. Rendre durables les écritures d’un bloc vérifié avant de journaliser sa validation. Regrouper les validations pour éviter une transaction par petit fichier. Le journal fait foi même si les partiels ont leur taille finale. Tout bloc non journalisé est téléchargé et écrit de nouveau.
5. Renommer chaque fichier dès que tous ses blocs sont validés et enregistrer assez d’état pour reconnaître un renommage déjà effectué en cas d’arrêt. Les petits fichiers terminés peuvent être accessibles pendant le transfert des gros fichiers.

Le journal associe l’empreinte du manifeste, la destination et les blocs validés. À la reprise, vérifier l’identité de l’export et rejouer les blocs nécessaires si un partiel manque ou présente une incohérence détectable, en préservant les fichiers déjà finalisés.

## Contrôle et performance

La GUI affiche phase, débit, octets traités, blocs validés et erreurs. Scan, entrées-sorties et codecs fonctionnent en arrière-plan. La pause cesse de lancer des blocs et laisse les opérations en cours atteindre leur point de validation. Une fermeture ou un arrêt brutal préserve la reprise depuis S3 à l’export ou le journal local à la restauration. La suppression des données de session est une action explicite distincte. Les erreurs réseau transitoires entraînent des tentatives à délai croissant. Lorsque les tentatives sont épuisées, conserver la progression. En cas de disque plein, accès refusé ou corruption, afficher la cause et le chemin ou l’objet, et conserver la session.

La cible est 1 Gbit/s dans chaque sens, soit 125 Mo/s théoriques, mesurés en octets effectivement transférés. À 2:1, cela exige environ 250 Mo/s de lecture et compression à l’export, ou d’écriture à la restauration. Les ouvertures, créations et validations des petits fichiers peuvent devenir le facteur limitant.

Les files relient les étapes avec une capacité bornée. L’export commence avec 4 à 8 envois simultanés et une concurrence de compression indépendante. La file de blocs compressés absorbe les écarts de débit. La restauration commence avec 4 à 8 téléchargements simultanés. Les écritures accumulées freinent le lancement de nouveaux blocs. Le plafond mémoire commun au transfert compte files, tampons et contextes zstd. Il est de 8 Go par défaut et peut atteindre 16 Go si la RAM le permet, sans réservation intégrale au démarrage.

## Critères d’acceptation

- Sur la charge de référence, vérifier l’identité octet pour octet et la conservation des dossiers vides.
- Vérifier le regroupement des petits fichiers et la progression simultanée de plusieurs blocs d’un gros fichier.
- Couper le réseau, fermer l’application et tuer le processus à l’export comme à la restauration. Vérifier la réutilisation des blocs validés, notamment après un PUT confirmé côté S3 seulement ou un arrêt pendant un renommage.
- Détecter la corruption d’un bloc et un changement source visible. Vérifier que le fichier corrompu ne reçoit pas son nom final et que le manifeste de l’export modifié reste non publié.
- Restaurer sur un autre PC Windows avec la seule URL publique. Vérifier la réactivité de la GUI, la mémoire bornée et l’absence d’archive locale complète.
- Sur la charge mixte avec un réseau plafonné à 1 Gbit/s, mesurer le temps total, le débit utile soutenu, le pic mémoire et le volume rejoué. Mesurer séparément le coût des petits fichiers et le débit sur les gros. Valider le niveau zstd 12 et les 4 à 8 transferts simultanés.
