// Declarative Jenkins pipeline for BuildCache.
//
// Every stage runs one step of scripts/ci.sh, so `scripts/ci.sh` on a
// developer machine (or scripts/ci.ps1 on Windows) runs the same commands.
// The parity step fails if this file names a step the scripts do not have.
//
// Status: supplied. It has not been run on, or checked by, a Jenkins
// controller; see PROJECT_STATUS.md and docs/ci.md.
//
// Agent (label "linux"): bash, git, a C compiler (the bundled SQLite),
// Rust 1.95+ with rustfmt and clippy, cargo-deny (the audit stage requires
// it), and Docker only when BUILD_IMAGE is set.
// Plugins: Pipeline, Git, Credentials Binding.

pipeline {
    agent { label 'linux' }

    options {
        timeout(time: 60, unit: 'MINUTES')
        disableConcurrentBuilds()
        buildDiscarder(logRotator(numToKeepStr: '30', artifactNumToKeepStr: '10'))
        skipDefaultCheckout(true)
    }

    parameters {
        booleanParam(name: 'BUILD_IMAGE', defaultValue: false,
            description: 'Build the container image and smoke-test it (needs Docker on the agent).')
        string(name: 'CACHE_URL', defaultValue: '',
            description: 'BuildCache server for the cache-enabled example build, e.g. http://buildcache.internal:8080. Empty skips that stage.')
        string(name: 'CACHE_NAMESPACE', defaultValue: 'main',
            description: 'Namespace on that server.')
        string(name: 'CACHE_CREDENTIALS_ID', defaultValue: 'buildcache-ci-token',
            description: 'ID of a secret-text credential holding the BuildCache token. Give pull-request jobs a read-only token.')
    }

    environment {
        CARGO_BUILD_JOBS = '2'
        CARGO_INCREMENTAL = '0'
        CARGO_TERM_COLOR = 'never'
        RUST_BACKTRACE = '1'
        CI_LOG_DIR = 'ci-logs'
        CI_REQUIRE_AUDIT = '1'
        DEMO_PORT = '18080'
    }

    stages {
        stage('Checkout') {
            steps {
                checkout scm
                sh 'git log -1 --format="%H %s"'
            }
        }
        stage('Toolchain') {
            steps { sh 'bash scripts/ci.sh toolchain' }
        }
        stage('CI parity') {
            steps { sh 'bash scripts/ci.sh parity' }
        }
        stage('Format') {
            steps { sh 'bash scripts/ci.sh fmt' }
        }
        stage('Lint') {
            steps { sh 'bash scripts/ci.sh clippy' }
        }
        stage('Unit tests') {
            steps { sh 'bash scripts/ci.sh unit-tests' }
        }
        stage('Integration and recovery tests') {
            steps { sh 'bash scripts/ci.sh integration-tests' }
        }
        stage('Release build') {
            steps { sh 'bash scripts/ci.sh release' }
        }
        stage('Secret scan and audit') {
            steps {
                sh 'bash scripts/ci.sh secret-scan'
                sh 'bash scripts/ci.sh audit'
            }
        }
        stage('Container image') {
            when { expression { return params.BUILD_IMAGE } }
            steps { sh 'bash scripts/ci.sh docker' }
        }
        stage('Cold/warm demo') {
            steps { sh 'bash scripts/ci.sh demo' }
        }
        stage('Benchmark smoke') {
            steps { sh 'bash scripts/ci.sh bench-smoke' }
        }
        stage('Cache-enabled build (remote cache)') {
            when { expression { return !(params.CACHE_URL ?: '').trim().isEmpty() } }
            steps {
                withCredentials([string(credentialsId: params.CACHE_CREDENTIALS_ID, variable: 'BUILDCACHE_TOKEN')]) {
                    // Single-quoted: the shell expands the variables, so the token
                    // is never part of the Groovy string. The CLI reads it from
                    // BUILDCACHE_TOKEN and never prints it.
                    sh '''#!/usr/bin/env bash
                        set -euo pipefail
                        mkdir -p ci-logs
                        target/release/buildcache --server "$CACHE_URL" --namespace "$CACHE_NAMESPACE" \
                            --json run --config examples/fixture/buildcache.toml | tee ci-logs/remote-cache-run.json
                    '''
                }
            }
        }
    }

    post {
        always {
            archiveArtifacts artifacts: 'ci-logs/**', allowEmptyArchive: true
        }
        success {
            archiveArtifacts artifacts: 'target/release/buildcache, target/bench-smoke/**/summary.*, demo-work/summary.txt, demo-work/reports.jsonl',
                fingerprint: true, allowEmptyArchive: true
        }
    }
}
