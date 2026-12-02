# E0 spike image: the pg_profiler runtime image plus pg_hint_plan (PG 17, 18, 19).
# PG 19 ships pg_plan_advice and pg_stash_advice in the stock image.
#   docker build --target postgres --build-arg PG_MAJOR=18 -t pgp-e0-base:18 .      (repo root)
#   docker build -f spike/e0/Dockerfile --build-arg V=18 -t pgp-e0:18 spike/e0
ARG V=18
FROM pgp-e0-base:${V}
ARG V
RUN apt-get update \
 && apt-get install -y --no-install-recommends postgresql-${V}-pg-hint-plan \
 && rm -rf /var/lib/apt/lists/*
