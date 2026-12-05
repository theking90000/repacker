# NetworkRepacker

Application graphique Windows en Rust et egui. À terme, elle exportera un dossier vers un stockage compatible S3 et le restaurera depuis une seule URL HTTPS publique, en streaming et avec reprise par bloc.

## État du projet

La fenêtre propose Exporter, Restaurer et Transferts. Dans **Exporter**, indiquez le nom d’un profil AWS déjà configuré sous Windows, l’endpoint HTTPS, le bucket et la région. Choisissez le dossier source et lancez **Exporter / reprendre**. **Nouvel export** attribue une nouvelle session. Pour un CDN, l’URL publique de base doit correspondre à la racine du bucket. La fenêtre vérifie le manifeste et l’accès aux objets avant d’afficher **Copier le lien**.

Dans **Restaurer**, collez le lien et choisissez un nouveau dossier de destination. Les commandes de reprise reprennent la dernière opération avec les mêmes paramètres. L’écran affiche le nombre de blocs validés et les erreurs. Les réglages et les plans privés sont conservés dans `%LOCALAPPDATA%\NetworkRepacker`. Les clés restent dans le profil AWS. La restauration utilise uniquement l’accès anonyme HTTPS.

Le noyau traite les fichiers ordinaires et les dossiers dans un ordre stable, y compris les entrées vides. Les blocs font 64 Mio par défaut, avec une limite de 128 Mio. Chaque bloc utilise une trame zstd indépendante au niveau 12 si elle réduit sa taille. Le manifeste JSON versionné référence les plages sur 64 bits et le SHA-256 des octets stockés. Le dépôt local reste utilisable pour les tests.

L’API `transport::S3Upload` envoie les blocs avec des PUT signés SigV4 et un adressage S3 par chemin. Chaque export crée un nouveau préfixe UUID, dans lequel les noms des objets dérivent de l’ordre des blocs. Le manifeste est envoyé après tous les blocs et après la vérification finale de l’inventaire source. L’appel renvoie la clé objet du manifeste. L’accès anonyme dépend de la configuration existante du stockage ou de sa distribution HTTPS. Un envoi interrompu peut laisser des blocs sous son préfixe.

L’API `transport::restore_https` lit une URL HTTPS de manifeste sans identifiants, paramètres ni fragment, puis télécharge les objets voisins par GET complets. Les clients signés et anonymes sont distincts et refusent les redirections. Les requêtes avancent par lots de quatre au maximum et les tailles du manifeste et des blocs sont bornées. La restauration vérifie les chemins, les plages, les longueurs et les empreintes, puis publie le dossier complet sans écraser une destination existante. Elle refuse les points de réanalyse détectés. Une interruption laisse un état local réutilisable.

`cargo test --lib` exécute les tests locaux, dont une fixture HTTP pour vérifier les requêtes signées, l’ordre de publication, le téléchargement anonyme et le rejet d’une corruption, d’un GET partiel ou d’une redirection. Le test S3 réel est ignoré par défaut et exige des paramètres de test explicites.

## Reprise durable

Pour reprendre un envoi, appeler `transport::S3Upload::upload_resumable` avec le même dossier source, préfixe, profil et répertoire de session local, en dehors de la source. Le plan local contient l’inventaire, les réglages et l’UUID, sans identifiants. S3 fait foi pour les blocs : l’application régénère les blocs localement et vérifie par GET signé les métadonnées, la longueur et le SHA-256 distants. Elle renvoie les blocs absents ou incohérents avant publication. Un manifeste déjà publié est comparé au résultat et aucun objet de cet export n’est réécrit s’il est déjà publié. La reprise exige l’accès signé en lecture aux objets et un stockage qui renvoie 404 pour un objet absent. Un verrou protège la session locale. Deux machines concurrentes ne doivent pas écrire dans le même export.

Le plan privé n’est pas transmis au bucket. La reprise sur un autre PC après perte du plan local exige un futur stockage séparé dont la confidentialité aura été vérifiée. Les objets S3 et leurs métadonnées conservent l’état des blocs validés.

À la restauration, un journal voisin lie le SHA-256 du manifeste au chemin de destination et au dossier partiel. Les plages écrites sont synchronisées avant l’ajout de l’empreinte du bloc au journal. À la réouverture, l’application relit les plages validées et reprend à partir de la première divergence ou de la fin du journal. La publication renomme le dossier complet sans remplacer la destination. Le journal est conservé pour reconnaître une publication déjà réalisée. Les tests locaux simulent une interruption, une écriture de journal tronquée et une confirmation PUT perdue.

### Lots et évolution du pipeline

À l’envoi, la lecture et zstd matérialisent des tampons par bloc. Les octets stockés sont copiés dans le lot de quatre avant le lancement des PUT. Le lot suivant attend la fin de tous les PUT du lot courant. À la réception, chaque GET alloue un tampon à la taille stockée. Tous les GET d’un lot se terminent avant sa consommation, puis le décodeur peut allouer un tampon supplémentaire à la taille décompressée.

Une évolution compatible consisterait à faire lire chaque plage source par un `Read` à la demande et à alimenter des workers persistants par une file bornée en octets, avec des limites distinctes pour les opérations réseau et disque. Pour les PUT signés qui exigent la taille et le hachage avant l’envoi, un fichier temporaire par bloc permettrait de calculer ces valeurs en flux puis de transmettre le fichier par morceaux. À la réception, le hachage des octets réseau et la décompression progresseraient ensemble vers les fichiers partiels, avec validation du journal seulement après réception complète et persistance. Le défaut reste 64 Mio et cette version refuse les blocs de plus de 128 Mio.

## Compiler et lancer sous Windows

Prérequis : Rust stable avec Cargo et rustfmt, cible Windows MSVC et outils de compilation C++ MSVC avec le SDK Windows. Cargo doit pouvoir récupérer les dépendances lors de la première compilation.

Depuis la racine du dépôt :

```powershell
cargo fmt --check
cargo check
cargo test --lib
cargo build
cargo run
```

On peut également ouvrir `target\debug\NetworkRepacker.exe` depuis l’Explorateur. L’exécutable ouvre une fenêtre graphique.

Les exigences des prochaines passes figurent dans [la spécification](SPECIFICATION.md).
