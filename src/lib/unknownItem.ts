/** Ids in `ids` that `known` does not contain, in `ids` order. */
export const missingFrom = (ids: string[], known: { unique_name: string }[]): string[] => {
  const have = new Set(known.map(k => k.unique_name));
  return ids.filter(id => !have.has(id));
};

/** Last path segment of a unique name, shown for ids the catalogue cannot name. */
export const shortId = (id: string): string => id.slice(id.lastIndexOf("/") + 1) || id;

/** Each tracked id with no craftable entry gets a "recipe unknown" card, named from the catalogue when the catalogue has it. */
export const recipeUnknown = (tracked: string[], craftable: { unique_name: string }[], catalog: { unique_name: string; name: string }[]): { id: string; name: string }[] =>
  missingFrom(tracked, craftable).map(id => ({ id, name: catalog.find(c => c.unique_name === id)?.name ?? id }));
