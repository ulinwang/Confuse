import { catalogs } from "./catalog.mjs";

export type CatalogDomain = keyof typeof catalogs;
export type CatalogMessage = string;
export type DomainCatalog = Readonly<Record<string, CatalogMessage>>;

export { catalogs };
