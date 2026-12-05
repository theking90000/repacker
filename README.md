# NetworkRepacker

Application graphique Windows en Rust et egui. À terme, elle exportera un dossier vers un stockage compatible S3 et le restaurera depuis une seule URL HTTPS publique, en streaming et avec reprise par bloc.

## État du projet

La fenêtre propose les vues Exporter, Restaurer et Transferts. Les actions de transfert dans la GUI sont désactivées. Les profils S3, les identifiants et la reprise durable restent à implémenter.

Le noyau Rust sait créer et relire un dépôt de blocs local de validation. Il traite les fichiers ordinaires et les dossiers, y compris les entrées vides. Le flux suit l’ordre lexical des chemins relatifs. Les blocs font 64 Mio par défaut, avec une limite de 128 Mio. Chaque bloc utilise une trame zstd indépendante (niveau 12) si elle réduit la taille. Le manifeste JSON versionné référence les plages sur 64 bits et le SHA-256 de chaque objet.

La restauration locale exige un nouveau chemin de destination sur un lecteur Windows et vérifie l’index avant d’écrire. Elle assemble les fichiers dans un dossier temporaire voisin avant de publier le dossier complet. Le noyau refuse les points de réanalyse détectés et les chemins Windows invalides. Un arrêt brutal peut laisser un dossier temporaire. Le dépôt de blocs sert aux vérifications internes et son format de stockage pourra évoluer avec le transport S3.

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
