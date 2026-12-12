# ADR 0002: Namespace-local content-addressable storage

Status: accepted (2026-12)

## Context

Namespaces are trust domains (`main`, `pr`, `release`). A global CAS would
deduplicate identical bytes across namespaces, but then a blob's lifetime
depends on references from every namespace, authorization must check that
the caller may know a blob exists in another namespace, and one tenant's
uploads could influence another's eviction.

## Decision

Blobs are stored per namespace (`cas/<ns-id>/…`), with metadata keyed by
`(ns_id, hash)`. References, quotas, GC and verification are all per
namespace.

## Consequences

- Authorization is a simple check of the namespace in the URL; existence of
  a blob in one namespace says nothing about another.
- GC needs no cross-namespace reference counting; a quota-limited namespace
  never evicts others' data.
- Identical outputs in two namespaces are stored twice. Cross-namespace
  deduplication is deferred.
