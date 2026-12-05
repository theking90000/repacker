# NetworkRepacker

Application graphique Windows en Rust et egui. À terme, elle exportera un dossier vers un stockage compatible S3 et le restaurera depuis une seule URL HTTPS publique, en streaming et avec reprise par bloc.

## État du projet

La première passe fournit une fenêtre et trois vues navigables : Exporter, Restaurer et Transferts. Les champs servent à présenter les parcours et les actions de transfert sont désactivées. Les profils S3, le stockage des identifiants, la compression, la restauration et la reprise restent à implémenter.

## Compiler et lancer sous Windows

Prérequis : Rust stable avec Cargo et rustfmt, cible Windows MSVC et outils de compilation C++ MSVC avec le SDK Windows. Cargo doit pouvoir récupérer les dépendances lors de la première compilation.

Depuis la racine du dépôt :

```powershell
cargo fmt --check
cargo check
cargo build
cargo run
```

On peut également ouvrir `target\debug\NetworkRepacker.exe` depuis l’Explorateur. L’exécutable ouvre une fenêtre graphique.

Les exigences des prochaines passes figurent dans [la spécification](SPECIFICATION.md).
