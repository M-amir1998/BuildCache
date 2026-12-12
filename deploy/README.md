# Deployment examples

| File | What it is | Status |
|---|---|---|
| [`prometheus/alerts.yml`](prometheus/alerts.yml) | Alerting rules for capacity, errors, corruption, GC and overload | YAML syntax-checked; not loaded into Prometheus; delivery untested |
| [`grafana/buildcache-dashboard.json`](grafana/buildcache-dashboard.json) | Overview dashboard (datasource variable `datasource`) | JSON syntax-checked; not imported into Grafana |

Example scrape configuration (with token auth, `/metrics` needs an admin
token unless `metrics.public = true`; keep the token in a file, not in the
config):

```yaml
scrape_configs:
  - job_name: buildcache
    metrics_path: /metrics
    authorization:
      type: Bearer
      credentials_file: /run/secrets/buildcache-admin
    static_configs:
      - targets: ["127.0.0.1:8080"]
```

Metric and log reference: [docs/observability.md](../docs/observability.md).
