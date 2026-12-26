// Run from the repository root with node --import tsx rust/registry/export.mjs.
// No server, model, local settings or database is used to produce these files.
import { writeFileSync } from 'node:fs';
import { studioTasks, listTasks, taskPackageIds, validateParams, serverTaskOf } from '../../src/server/tasks/registry.ts';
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

// Load-time data only. The service never executes TypeScript or reads the
// user's model files to decide how to register a package.
const packages = {};
for (const spec of loadSpecs()) {
  for (const pkg of spec.packages) {
    const task = listTasks().find((t) => taskPackageIds(t).includes(pkg.id));
    packages[pkg.id] = {
      family: spec.family,
      directory: pkg.directory,
      sessionOptions: task?.sessionOptions?.(pkg),
    };
  }
}

// Compare every Rust request builder against the actual TypeScript builders.
// Use non-musical placeholders and exercise both Vevo2 melody modes.
const cases = [];
for (const task of listTasks()) {
  for (const full of [false, true]) {
    const input = {};
    for (const field of task.fields) {
      if (!full && !field.required) continue;
      input[field.name] = field.kind === 'number'
        ? (field.name === 'regionEnd' ? 2 : field.min ?? 1)
        : field.values?.[0]?.value ?? 'test';
    }
    const validated = validateParams(task, input);
    if (!validated.ok) throw new Error(validated.error);
    const staged = Object.fromEntries(task.inputRoles
      .filter((role) => full || !task.optionalInputRoles?.includes(role))
      .map((role) => [role, '/test/' + role]));
    cases.push({
      id: task.id, input, staged, params: validated.value,
      task: serverTaskOf(task, staged),
      request: task.buildRequest(validated.value, staged),
    });
  }
}
for (const [name, value] of Object.entries({ packages, cases })) {
  writeFileSync(new URL('./' + name + '.json', import.meta.url), JSON.stringify(value, null, 2) + '\n');
}
