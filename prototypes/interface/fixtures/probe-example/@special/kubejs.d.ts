// Written by hand to try completion without running the game: NOT ProbeJS output.

type ItemId =
  | "minecraft:copper_ingot"
  | "minecraft:iron_ingot"
  | "mythicmetals:bronze_ingot"
  | "createbigcannons:bronze_ingot"
  | "createbigcannons:bronze_block"
  | "create:blaze_burner"
  | "create:empty_blaze_burner"
  | "create:chromatic_compound";
type ItemTag = "#c:ingots/copper" | "#c:ingots/tin" | "#c:ingots/bronze";
type Ingredient = ItemId | ItemTag | ItemStack | (string & {});

interface ItemStack {
  /** Number of items in the stack. */
  count: number;
  readonly id: string;
  withCount(count: number): ItemStack;
}

interface RecipeFilter {
  id?: string;
  mod?: string;
  type?: string;
  input?: Ingredient;
  output?: Ingredient;
}

interface CreateRecipe {
  /** Requires a lit Blaze Burner. */
  heated(): CreateRecipe;
  /** Requires a superheated Blaze Burner. */
  superheated(): CreateRecipe;
  processingTime(ticks: number): CreateRecipe;
}

interface RecipesEvent {
  /** Removes every recipe matching the filter. */
  remove(filter: RecipeFilter): void;
  /** Adds a shapeless recipe. */
  shapeless(result: Ingredient, ingredients: Ingredient[]): void;
  /** Adds a shaped recipe. */
  shaped(result: Ingredient, pattern: string[], key: Record<string, Ingredient>): void;
  recipes: {
    create: {
      mixing(result: Ingredient, ingredients: Ingredient[]): CreateRecipe;
      compacting(result: Ingredient, ingredients: Ingredient[]): CreateRecipe;
    };
  };
}

declare const ServerEvents: {
  /** Changes recipes when the server loads or after /reload. */
  recipes(handler: (event: RecipesEvent) => void): void;
};
declare const Item: { of(id: ItemId | (string & {}), count?: number): ItemStack };
declare const Java: { loadClass(name: string): any };
