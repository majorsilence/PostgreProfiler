# E0 spike: plan forcing

Throwaway experiments behind [docs/PLAN-FORCING-SPIKE.md](../../docs/PLAN-FORCING-SPIKE.md). Not part of the
extension and not built by CI.

| File | What it does |
|---|---|
| `Dockerfile` | the pg_profiler runtime image plus `pg_hint_plan` (PG 17 and 18; PG 19 also has it, and ships `pg_plan_advice` and `pg_stash_advice` itself) |
| `setup.sql`, `skew.sql` | the corpus schema and data, and the statistics change |
| `translate.py` | stored EXPLAIN JSON plan to `pg_hint_plan` hints, to PG 19 plan advice, and to the planner switches neither can name |
| `run.py` | the experiment: baseline plans, statistics change, then every forcing mechanism |
| `bench.py` | planning cost of each mechanism |
| `analyze.py` | summary of the result files |

To rerun it for one major version `V` (17, 18 or 19), from the repository root:

```sh
docker build --target postgres --build-arg PG_MAJOR=V -t pgp-e0-base:V .
docker build -f spike/e0/Dockerfile --build-arg V=V -t pgp-e0:V spike/e0
docker run -d --name pgp-e0-V -e POSTGRES_HOST_AUTH_METHOD=trust pgp-e0:V \
  postgres -c shared_preload_libraries=pg_profiler,pg_hint_plan          # PG 19: add ,pg_stash_advice
python spike/e0/run.py pgp-e0-V V spike/e0/results/e0-V.json
python spike/e0/bench.py pgp-e0-V V spike/e0/results/e0-V.json
python spike/e0/analyze.py spike/e0/results/e0-*.json
docker rm -f pgp-e0-V; docker rmi pgp-e0:V pgp-e0-base:V
```

`run.py` and `bench.py` talk to the container through `docker exec` and need only Python 3 on the host.
