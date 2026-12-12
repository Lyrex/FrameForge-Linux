/** Ids in `ids` that `known` does not contain, in `ids` order. */
export const missingFrom = (ids: string[], known: { unique_name: string }[]): string[] => {
  const have = new Set(known.map(k => k.unique_name));
  return ids.filter(id => !have.has(id));
};

/** Last path segment of a unique name, shown for ids the catalogue cannot name. */
export const shortId = (id: string): string => id.slice(id.lastIndexOf("/") + 1) || id;
