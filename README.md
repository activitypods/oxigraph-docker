# oxigraph-docker

A SPARQL server based on [Oxigraph](https://github.com/oxigraph/oxigraph) which can handle multiple datasets, created and deleted on demand. It implements the subset of the Fuseki HTTP API used by [SemApps](https://github.com/assemblee-virtuelle/semapps) and [ActivityPods](https://github.com/activitypods/activitypods), so it can replace Fuseki without changes.

Each dataset is a separate RocksDB store, opened on first request and closed after some inactivity.

## Usage

```bash
docker build -t activitypods/oxigraph .
docker run -p 3030:3030 -v ./data:/data -e ADMIN_PASSWORD=admin activitypods/oxigraph
```

## Configuration

| Variable                     | Default        | Description                                                  |
| ---------------------------- | -------------- | ------------------------------------------------------------ |
| `BIND`                       | `0.0.0.0:3030` | Address to listen on                                         |
| `DATA_DIR`                   | `/data`        | Datasets are stored in `databases/`, backups in `backups/`   |
| `ADMIN_USER`                 | `admin`        | Basic auth user                                              |
| `ADMIN_PASSWORD`             |                | Basic auth password. If not set, no authentication          |
| `FLUSH_AFTER`                | `30`           | Seconds of inactivity after which a dataset is flushed       |
| `CLOSE_AFTER`                | `300`          | Seconds of inactivity after which a dataset is closed        |
| `MAX_OPEN_DATASETS`          | `100`          | Maximum number of datasets opened at the same time           |
| `MAX_OPEN_FILES_PER_DATASET` | `64`           | RocksDB `max_open_files` for each dataset                    |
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
- `GET /$/ping`
- `GET /$/server`: version and number of opened datasets

### SPARQL

- `/{name}/query`: [SPARQL 1.1 query](https://www.w3.org/TR/sparql11-protocol/)
- `/{name}/update`: SPARQL 1.1 update
- `/{name}/sparql` and `/{name}`: query or update
- `/{name}/data`: [Graph Store Protocol](https://www.w3.org/TR/sparql11-http-rdf-update/) on the whole dataset, or on a graph with `?graph=` or `?default`. `GET` dumps, `POST` adds (with the bulk loader), `PUT` replaces.

As with Fuseki, the default graph is not the union of the named graphs.

## Benchmark

`bench/bench.mjs` creates many datasets, runs queries and updates on some of them, and reports latencies and memory usage. It works against Fuseki too.

```bash
node bench/bench.mjs --url http://localhost:3030 --container <container-name> --datasets 500 --active 50
```

## License

Like Oxigraph, this project is licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option. The SPARQL protocol handling is adapted from oxigraph-cli.
