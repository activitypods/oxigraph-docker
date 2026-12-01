// Usage: node bench/bench.mjs --url http://localhost:3030 --container oxigraph [--datasets 500] [--active 50]
import { execFile } from 'node:child_process';
import { readFile } from 'node:fs/promises';
import { parseArgs, promisify } from 'node:util';

const { values: args } = parseArgs({
  options: {
    url: { type: 'string', default: 'http://localhost:3030' },
    user: { type: 'string', default: 'admin' },
    password: { type: 'string', default: 'admin' },
    container: { type: 'string' },
    pid: { type: 'string' },
    datasets: { type: 'string', default: '500' },
    resources: { type: 'string', default: '300' },
    active: { type: 'string', default: '50' },
    duration: { type: 'string', default: '120' },
    concurrency: { type: 'string', default: '16' },
    idle: { type: 'string', default: '45' },
    prefix: { type: 'string', default: 'bench' },
    'skip-load': { type: 'boolean', default: false },
    cleanup: { type: 'boolean', default: false }
  }
});

const N = parseInt(args.datasets);
const RESOURCES = parseInt(args.resources);
const ACTIVE = Math.min(parseInt(args.active), N);
const CONCURRENCY = parseInt(args.concurrency);
const auth = `Basic ${Buffer.from(`${args.user}:${args.password}`).toString('base64')}`;
const names = Array.from({ length: N }, (_, i) => `${args.prefix}${i}`);
const base = name => `http://localhost:3000/${name}`;

// Same assembler as SemApps' non-secure dataset template, so the script works against Fuseki too
const assembler = name => `@prefix : <http://base/#> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix tdb2: <http://jena.apache.org/2016/tdb#> .
@prefix ja: <http://jena.hpl.hp.com/2005/11/Assembler#> .
@prefix fuseki: <http://jena.apache.org/fuseki#> .
:service a fuseki:Service ;
  fuseki:name "${name}" ;
  fuseki:serviceQuery "query", "sparql" ;
  fuseki:serviceUpdate "update" ;
  fuseki:serviceReadWriteGraphStore "data" ;
  fuseki:dataset :dataset .
:dataset a tdb2:DatasetTDB2 ;
  tdb2:location "/fuseki/databases/${name}" .
`;

const request = async (path, { method = 'POST', body, contentType, accept } = {}) => {
  const headers = { Authorization: auth };
  if (contentType) headers['Content-Type'] = contentType;
  if (accept) headers.Accept = accept;
  const response = await fetch(`${args.url}${path}`, { method, body, headers });
  const text = await response.text();
  if (!response.ok) throw new Error(`${method} ${path}: ${response.status} ${text.slice(0, 300)}`);
  return text;
};

const update = (name, query) => request(`/${name}/update`, { body: query, contentType: 'application/sparql-update' });
const query = (name, q) =>
  request(`/${name}/query`, {
    body: q,
    contentType: 'application/sparql-query',
    accept: 'application/sparql-results+json'
  });

const PREFIXES = `PREFIX ldp: <http://www.w3.org/ns/ldp#>
PREFIX as: <https://www.w3.org/ns/activitystreams#>
PREFIX dc: <http://purl.org/dc/terms/>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
`;

const note = (name, id, date = new Date()) => {
  const uri = `<${base(name)}/data/as/note/${id}>`;
  return `${uri} a as:Note ;
    as:attributedTo <${base(name)}> ;
    as:content "Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor incididunt ${id}" ;
    as:name "Note ${id}" ;
    as:published "${date.toISOString()}"^^xsd:dateTime ;
    dc:created "${date.toISOString()}"^^xsd:dateTime ;
    dc:modified "${date.toISOString()}"^^xsd:dateTime ;
    dc:creator <${base(name)}> ;
    as:to <https://www.w3.org/ns/activitystreams#Public> ;
    as:tag <${base(name)}/data/tags/${id % 20}> .
  <${base(name)}/data/as/note> ldp:contains ${uri} .
`;
};

const profile = name => `<${base(name)}> a as:Person ;
    as:preferredUsername "${name}" ;
    as:name "User ${name}" ;
    as:inbox <${base(name)}/inbox> ;
    as:outbox <${base(name)}/outbox> .
  <${base(name)}/data/as/note> a ldp:Container, ldp:BasicContainer .
`;

const loadDataset = async name => {
  await request('/$/datasets', { body: assembler(name), contentType: 'text/turtle' });
  await update(name, `${PREFIXES} INSERT DATA { ${profile(name)} }`);
  for (let start = 0; start < RESOURCES; start += 50) {
    const notes = [];
    for (let i = start; i < Math.min(start + 50, RESOURCES); i++) notes.push(note(name, i));
    await update(name, `${PREFIXES} INSERT DATA { ${notes.join('\n')} }`);
  }
};

const operations = {
  listContainer: name =>
    query(
      name,
      `${PREFIXES} SELECT ?s ?p ?o WHERE { <${base(name)}/data/as/note> ldp:contains ?s . ?s ?p ?o . ?s as:published ?d } ORDER BY DESC(?d) LIMIT 200`
    ),
  getResource: name =>
    query(
      name,
      `${PREFIXES} SELECT ?p ?o WHERE { <${base(name)}/data/as/note/${Math.floor(Math.random() * RESOURCES)}> ?p ?o }`
    ),
  createResource: name =>
    update(name, `${PREFIXES} INSERT DATA { ${note(name, `new-${Date.now()}-${Math.random().toString(36).slice(2)}`)} }`),
  patchResource: name => {
    const uri = `<${base(name)}/data/as/note/${Math.floor(Math.random() * RESOURCES)}>`;
    return update(
      name,
      `${PREFIXES} DELETE { ${uri} dc:modified ?m } INSERT { ${uri} dc:modified "${new Date().toISOString()}"^^xsd:dateTime } WHERE { ${uri} dc:modified ?m }`
    );
  }
};
const mix = [
  ...Array(5).fill('listContainer'),
  ...Array(3).fill('getResource'),
  'createResource',
  'patchResource'
];

// Memory sampling through docker stats
const execFileAsync = promisify(execFile);
const toMiB = s => {
  const m = s.match(/([\d.]+)\s*([KMG]i?B|B)/);
  if (!m) return NaN;
  const factor = { B: 1 / 1048576, KiB: 1 / 1024, KB: 1 / 1024, MiB: 1, MB: 1, GiB: 1024, GB: 1024 }[m[2]];
  return parseFloat(m[1]) * factor;
};
const memory = async () => {
  if (args.pid) {
    const status = await readFile(`/proc/${args.pid}/status`, 'utf8');
    return parseInt(status.match(/VmRSS:\s+(\d+)/)[1]) / 1024;
  }
  if (!args.container) return NaN;
  const { stdout } = await execFileAsync('docker', ['stats', '--no-stream', '--format', '{{.MemUsage}}', args.container]);
  return toMiB(stdout.split('/')[0]);
};
let peak = 0;
let sampling = true;
const sampler = (async () => {
  while (sampling && (args.container || args.pid)) {
    peak = Math.max(peak, (await memory()) || 0);
    await new Promise(r => setTimeout(r, 1000));
  }
})();

const percentile = (values, p) => {
  if (!values.length) return NaN;
  const sorted = [...values].sort((a, b) => a - b);
  return sorted[Math.min(sorted.length - 1, Math.floor((p / 100) * sorted.length))];
};

const results = [];
const phase = async (label, fn) => {
  peak = 0;
  const started = Date.now();
  const latencies = await fn();
  const seconds = (Date.now() - started) / 1000;
  const row = {
    phase: label,
    seconds: seconds.toFixed(1),
    ops: latencies?.length ?? '',
    'ops/s': latencies ? (latencies.length / seconds).toFixed(1) : '',
    'p50 ms': latencies ? percentile(latencies, 50).toFixed(1) : '',
    'p95 ms': latencies ? percentile(latencies, 95).toFixed(1) : '',
    'peak MiB': peak ? peak.toFixed(0) : '',
    'end MiB': (await memory()).toFixed(0)
  };
  results.push(row);
  console.log(row);
};

const pool = async (items, worker) => {
  const latencies = [];
  let next = 0;
  await Promise.all(
    Array.from({ length: CONCURRENCY }, async () => {
      while (next < items.length) {
        const item = items[next++];
        const start = performance.now();
        await worker(item);
        latencies.push(performance.now() - start);
      }
    })
  );
  return latencies;
};

const wait = seconds => new Promise(r => setTimeout(r, seconds * 1000));

console.log(`Start: ${(await memory()).toFixed(0)} MiB`);

if (!args['skip-load']) {
  await phase(`create + load ${N} datasets (${RESOURCES} resources each)`, () => pool(names, loadDataset));
  await phase(`idle ${args.idle}s`, async () => wait(parseInt(args.idle)));
}

await phase(`activity on ${ACTIVE} datasets for ${args.duration}s`, async () => {
  const latencies = [];
  const end = Date.now() + parseInt(args.duration) * 1000;
  await Promise.all(
    Array.from({ length: CONCURRENCY }, async () => {
      while (Date.now() < end) {
        const name = names[Math.floor(Math.random() * ACTIVE)];
        const op = mix[Math.floor(Math.random() * mix.length)];
        const start = performance.now();
        await operations[op](name);
        latencies.push(performance.now() - start);
      }
    })
  );
  return latencies;
});

await phase(`sweep: one query on each of the ${N} datasets`, () => pool(names, operations.listContainer));
await phase(`idle ${args.idle}s`, async () => wait(parseInt(args.idle)));

if (args.cleanup) {
  await phase(`delete ${N} datasets`, () => pool(names, name => request(`/$/datasets/${name}`, { method: 'DELETE' })));
}

sampling = false;
await sampler;
console.table(results);
