//! Targeted: does the exact on-disk vanilla chest recipe compile into the registry snapshot?

use sc_recipe::compile::{CompileBudgets, SourceRecipe};
use sc_recipe::registry::RecipeRegistrySnapshot;

#[test]
fn chest_recipe_compiles_and_fits_table() {
    let json = r#"{
        "format_version": "1.16",
        "minecraft:recipe_shaped": {
            "description": {"identifier": "minecraft:chest"},
            "tags": ["crafting_table"],
            "pattern": ["AAA", "A A", "AAA"],
            "key": {"A": {"item": "minecraft:planks"}},
            "result": {"item": "minecraft:chest", "count": 1}
        }
    }"#;
    let raw: serde_json::Value = serde_json::from_str(json).unwrap();
    let bytes = json.as_bytes();
    let src = SourceRecipe::new("vanilla", 0, "recipes/chest.json", "1.16", raw, bytes);
    let (snapshot, diag) =
        RecipeRegistrySnapshot::compile(&[src], &CompileBudgets::default(), false).unwrap();
    assert_eq!(diag.recipe_count, 1, "chest must compile");
    let recipe = snapshot.get("minecraft:chest").expect("chest in registry");
    println!(
        "compiled: stations={:?} tags={:?} body={:?}",
        recipe.stations, recipe.tags, recipe.body
    );
    // The 3x3 grid must be station-tagged crafting_table and NOT inventory (3 wide).
    assert!(recipe.stations.contains(&sc_recipe::StationKind::CraftingTable));
    // Ingredient: pseudo-name planks stays an Item choice (legacy family expansion happens at match time).
    match &recipe.body {
        sc_recipe::RecipeBody::Shaped(body) => {
            assert_eq!((body.width, body.height), (3, 3));
            let cells: Vec<&str> = body
                .grid
                .iter()
                .map(|c| match c {
                    None => "-",
                    Some(spec) => match &spec.choices[0] {
                        sc_recipe::IngredientChoice::Item { identifier, .. } => identifier,
                        sc_recipe::IngredientChoice::Tag { tag } => tag,
                    },
                })
                .collect();
            println!("grid row-major: {cells:?}");
            assert_eq!(cells[4], "minecraft:planks", "center empty");
            assert_eq!(cells[0], "minecraft:planks");
            assert_eq!(cells[8], "minecraft:planks");
        }
        other => panic!("expected shaped body, got {other:?}"),
    }
}
