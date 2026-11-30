//! One-off diagnostic: replicate `load_version` (SCPreLoad) recipe-source
//! collection and `load_recipe_registry` (SCLoad) compilation against the
//! on-disk version pack, printing counts / errors / disabled entries so the
//! wire-path failure can be localized.

use sc_packloader::pack_loader::pack::zipped::PackSource;
use sc_packloader::recipe_source::{
    read_recipes_from_resource_pack, RecipeSourceBudgets, RecipeSourceFile,
};
use sc_packloader::version_control::loader::VersionPackLoader;
use sc_recipe::RecipeRegistrySnapshot;

fn main() {
    let mut args = std::env::args().skip(1);
    let pack_dir = args
        .next()
        .unwrap_or_else(|| "version_packs".to_string());
    let loader = VersionPackLoader::new(std::path::PathBuf::from(&pack_dir));
    let packs = loader.get_versions();
    println!("version packs: {}", packs.len());
    let Some(mut selected) = packs.into_iter().max_by(|l, r| {
        l.manifest
            .protocol_version
            .cmp(&r.manifest.protocol_version)
    }) else {
        eprintln!("no version pack found");
        return;
    };
    println!(
        "selected: {} (protocol {})",
        selected.manifest.name, selected.manifest.protocol_version
    );

    let mut behavior_packs = selected.take_behavior_packs();
    println!("nested behavior packs: {}", behavior_packs.len());
    behavior_packs.sort_by(|(a, _), (b, _)| a.cmp(b));

    let budgets = RecipeSourceBudgets::default();
    let mut files: Vec<RecipeSourceFile> = Vec::new();
    let mut errors = Vec::new();
    for (order, (version, pack)) in behavior_packs.iter().enumerate() {
        let (mut f, mut e) = read_recipes_from_resource_pack(pack, order, &budgets);
        println!(
            "  pack[{}] {:?} {:?}: {} recipe files, {} errors",
            order,
            version,
            pack.manifest.name,
            f.len(),
            e.len()
        );
        for err in &e {
            println!("    err: {err}");
        }
        files.append(&mut f);
        errors.append(&mut e);
    }
    println!("total recipe files: {}, total errors: {}", files.len(), errors.len());

    let inputs: Vec<sc_recipe::SourceRecipe> = files
        .iter()
        .map(|file| {
            sc_recipe::SourceRecipe::from_parts(
                file.pack_name.clone(),
                file.pack_order,
                file.relative_path.clone(),
                file.format_version.clone(),
                file.raw.clone(),
                file.fingerprint,
                file.raw_bytes,
            )
        })
        .collect();
    drop(files);
    match RecipeRegistrySnapshot::compile(&inputs, &sc_recipe::CompileBudgets::default(), false) {
        Ok((snapshot, diagnostics)) => {
            println!(
                "compiled: {} recipes, {} disabled, fingerprint {}",
                diagnostics.recipe_count,
                diagnostics.disabled.len(),
                diagnostics.fingerprint.hex()
            );
            for d in diagnostics.disabled.iter().take(20) {
                println!("  disabled: {} -> {}", d.identifier, d.reason);
            }
            if diagnostics.disabled.len() > 20 {
                println!("  ... and {} more", diagnostics.disabled.len() - 20);
            }
        }
        Err(error) => {
            println!("COMPILE ERROR (registry stays empty): {error}");
        }
    }
}
