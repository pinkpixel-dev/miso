// Run from the repository root with node --import tsx rust/registry/export.mjs.
// No server, model, local settings or database is used to produce these files.
import { writeFileSync } from 'node:fs';
import { studioTasks } from '../../src/server/tasks/registry.ts';
import { loadSpecs, specVersion } from '../../src/server/catalog/registry.ts';
import { buildCatalog } from '../../src/server/catalog/merge.ts';

const { families } = buildCatalog({
  specs: loadSpecs(),
  live: { kind: 'scanning' },
  installs: [],
  specVersion: specVersion(),
  backendUrl: '',
});
for (const [name, value] of Object.entries({
  tasks: studioTasks(),
  catalog: { families, specVersion: specVersion() },
})) {
  writeFileSync(new URL('./' + name + '.json', import.meta.url), JSON.stringify(value, null, 2) + '\n');
}
