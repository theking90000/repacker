# NetworkRepacker

Application graphique Windows en Rust et egui. À terme, elle exportera un dossier vers un stockage compatible S3 et le restaurera depuis une seule URL HTTPS publique, en streaming et avec reprise par bloc.

## État du projet

La fenêtre propose les vues Exporter, Restaurer et Transferts. Les actions réseau sont disponibles via la bibliothèque Rust pour validation. Leur intégration dans la fenêtre, les profils, le stockage permanent des identifiants et la reprise durable restent à implémenter.

Le noyau traite les fichiers ordinaires et les dossiers dans un ordre stable, y compris les entrées vides. Les blocs font 64 Mio par défaut, avec une limite de 128 Mio. Chaque bloc utilise une trame zstd indépendante au niveau 12 si elle réduit sa taille. Le manifeste JSON versionné référence les plages sur 64 bits et le SHA-256 des octets stockés. Le dépôt local reste utilisable pour les tests.

L’API `transport::S3Upload` envoie les blocs avec des PUT signés SigV4 et un adressage S3 par chemin. Chaque export crée un nouveau préfixe UUID, dans lequel les noms des objets dérivent de l’ordre des blocs. Le manifeste est envoyé après tous les blocs et après la vérification finale de l’inventaire source. L’appel renvoie la clé objet du manifeste. L’accès anonyme dépend de la configuration existante du stockage ou de sa distribution HTTPS. Un envoi interrompu peut laisser des blocs sous son préfixe.

L’API `transport::restore_https` lit une URL HTTPS de manifeste sans identifiants, paramètres ni fragment, puis télécharge les objets voisins par GET complets. Les clients signés et anonymes sont distincts et refusent les redirections. Les requêtes avancent par lots de quatre au maximum et les tailles du manifeste et des blocs sont bornées. La restauration vérifie les chemins, les plages, les longueurs et les empreintes, puis publie le dossier complet sans écraser une destination existante. Elle refuse les points de réanalyse détectés. Un arrêt brutal peut laisser un dossier temporaire.

`cargo test --lib` exécute les tests locaux, dont une fixture HTTP pour vérifier les requêtes signées, l’ordre de publication, le téléchargement anonyme et le rejet d’une corruption, d’un GET partiel ou d’une redirection. Le test S3 réel est ignoré par défaut et exige des paramètres de test explicites.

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
