# oxigraph-docker

A SPARQL server based on [Oxigraph](https://github.com/oxigraph/oxigraph) which can handle multiple datasets, created and deleted on demand. It implements the subset of the Fuseki HTTP API used by [SemApps](https://github.com/assemblee-virtuelle/semapps) and [ActivityPods](https://github.com/activitypods/activitypods), so it can replace Fuseki without changes.

Each dataset is a separate RocksDB store, opened on first request and closed after some inactivity.

## Usage

```bash
docker run -p 3030:3030 -v ./data/oxigraph:/data -e ADMIN_PASSWORD=admin activitypods/oxigraph
```

### With docker-compose

```yaml
services:
  oxigraph:
    image: activitypods/oxigraph:1
    container_name: oxigraph
    restart: always
    volumes:
      - ./data/oxigraph:/data
    ports:
      - '3030:3030'
    environment:
      ADMIN_PASSWORD: ${OXIGRAPH_PASSWORD}
    mem_limit: 1g
```

The image has a healthcheck (`oxigraph-server healthcheck`, which calls `/$/ping`), so other services can wait for it:

```yaml
    depends_on:
      oxigraph:
        condition: service_healthy
```

Each opened dataset uses a few MB of memory, so with the default `MAX_OPEN_DATASETS` the server stays under 500 MB.

### Replacing Fuseki

The port, the admin user, the `ADMIN_PASSWORD` variable and the layout of the data directory (`databases/`, `backups/`) are the same as with Fuseki, so the `fuseki` service of a docker-compose file can be replaced by the one above. Existing data must be exported from Fuseki and loaded through the `/{name}/data` endpoint.

## Configuration

| Variable                     | Default        | Description                                                  |
| ---------------------------- | -------------- | ------------------------------------------------------------ |
| `BIND`                       | `0.0.0.0:3030` | Address to listen on                                         |
| `DATA_DIR`                   | `/data`        | Datasets are stored in `databases/`, backups in `backups/`   |
| `ADMIN_USER`                 | `admin`        | Basic auth user                                              |
| `ADMIN_PASSWORD`             |                | Basic auth password. If not set, no authentication           |
| `FLUSH_AFTER`                | `30`           | Seconds of inactivity after which a dataset is flushed       |
| `CLOSE_AFTER`                | `300`          | Seconds of inactivity after which a dataset is closed        |
| `MAX_OPEN_DATASETS`          | `100`          | Maximum number of datasets opened at the same time           |
| `MAX_OPEN_FILES_PER_DATASET` | `64`           | RocksDB `max_open_files` for each dataset                    |
| `WRITE_BUFFER_SIZE`          | `4194304`      | RocksDB `write_buffer_size` in bytes                         |
| `ARENA_BLOCK_SIZE`           | `65536`        | RocksDB `arena_block_size` in bytes                          |
| `QUERY_TIMEOUT`              |                | Query timeout in seconds                                     |
| `HTTP_TIMEOUT`               | `600`          | HTTP requests timeout in seconds                             |

## API

### Datasets

- `GET /$/datasets`: list datasets
- `POST /$/datasets`: create a dataset, with a `dbName` parameter or a Fuseki assembler (`text/turtle`, only `fuseki:name` is read). Returns 409 if it already exists.
- `GET /$/datasets/{name}`: 200 if the dataset exists, 404 otherwise
- `DELETE /$/datasets/{name}`: delete a dataset and its files
- `POST /$/backup/{name}`: dump the dataset to `backups/{name}_yyyy-MM-dd_HH-mm-ss.nq.gz`. Returns a task ID.
- `GET /$/tasks/{id}`: status of a task (`finished` and `success` are set once it is done)
- `GET /$/ping` (no authentication)
- `GET /$/server`: version and number of opened datasets

### SPARQL

- `/{name}/query`: [SPARQL 1.1 query](https://www.w3.org/TR/sparql11-protocol/)
- `/{name}/update`: SPARQL 1.1 update
- `/{name}/sparql` and `/{name}`: query or update
- `/{name}/data`: [Graph Store Protocol](https://www.w3.org/TR/sparql11-http-rdf-update/) on the whole dataset, or on a graph with `?graph=` or `?default`. `GET` dumps, `POST` adds (with the bulk loader), `PUT` replaces.

As with Fuseki, the default graph is not the union of the named graphs.

### Differences with Oxigraph

To behave like Fuseki, on which SemApps relies:

- CONSTRUCT results in JSON-LD are shaped like Jena's output: `@type` for `rdf:type`, a single object or a `@graph`, native booleans and numbers.
- CONSTRUCT results in Turtle use the prefixes of the query, without duplicate triples.
- The [XPath math functions](https://www.w3.org/2005/xpath-functions/math) are available.
- Updates of a dataset are executed one at a time.

Oxigraph is used through a patched copy in `vendor/oxigraph`, which allows to set the RocksDB write buffer, arena block size and number of info log files.

## Benchmark

`bench/bench.mjs` creates many datasets, runs queries and updates on some of them, and reports latencies and memory usage. It works against Fuseki too.

```bash
node bench/bench.mjs --url http://localhost:3030 --container <container-name> --datasets 500 --active 50
```

## License

Like Oxigraph, this project is licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option. The SPARQL protocol handling is adapted from oxigraph-cli.
