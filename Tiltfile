# Tiltfile used to deploy Satori for the integration tests.
#
# The tests create the cluster with ctlptl (see ctlptl.yaml), write the
# component configuration into SATORI_TEST_DIR and then run Tilt with:
#
#   SATORI_TEST_DIR=<dir>
#   SATORI_TEST_NAMESPACE=<namespace>
#   SATORI_TEST_USE_S3=0|1
#   SATORI_TEST_GARAGE_ACCESS_KEY=<key>
#   SATORI_TEST_GARAGE_SECRET_KEY=<secret>
#   SATORI_TEST_GARAGE_REGION=<region>
#
# See satori-testing-utils/src/tilt.rs for the test side of this contract.

allow_k8s_contexts('kind-satori-integration-tests')

test_dir = os.getenv('SATORI_TEST_DIR')
if not test_dir:
    fail('SATORI_TEST_DIR is not set')

namespace = os.getenv('SATORI_TEST_NAMESPACE')
if not namespace:
    fail('SATORI_TEST_NAMESPACE is not set')

use_s3 = os.getenv('SATORI_TEST_USE_S3', '0') == '1'

garage_access_key = os.getenv('SATORI_TEST_GARAGE_ACCESS_KEY', 'garageadmin')
garage_secret_key = os.getenv('SATORI_TEST_GARAGE_SECRET_KEY', 'garageadminsecret')
garage_region = os.getenv('SATORI_TEST_GARAGE_REGION', 'garage')

registry_host = os.getenv('SATORI_TEST_REGISTRY_HOST', 'localhost:5005')
default_registry(registry_host)
disable_snapshots()

# Build the component container images with Nix and push them to the local
# registry created by ctlptl.
custom_build(
    'satori-archiver',
    'set -eu; image="$(nix build --no-link --print-out-paths .#satori-archiver-container-image)"; skopeo copy --dest-tls-verify=false "docker-archive:$image" "docker://$EXPECTED_REF"',
    deps=[
        'Cargo.toml',
        'Cargo.lock',
        'flake.nix',
        'flake.lock',
        'satori-archiver',
        'satori-common',
        'satori-storage',
    ],
    skips_local_docker=True,
)

custom_build(
    'satori-event-processor',
    'set -eu; image="$(nix build --no-link --print-out-paths .#satori-event-processor-container-image)"; skopeo copy --dest-tls-verify=false "docker-archive:$image" "docker://$EXPECTED_REF"',
    deps=[
        'Cargo.toml',
        'Cargo.lock',
        'flake.nix',
        'flake.lock',
        'satori-common',
        'satori-event-processor',
    ],
    skips_local_docker=True,
)

def metadata(name):
    return {'name': name, 'namespace': namespace}

storage_config = str(read_file(os.path.join(test_dir, 'storage.toml')))
event_processor_config = str(read_file(os.path.join(test_dir, 'event-processor.toml')))

objects = [
    {
        'apiVersion': 'v1',
        'kind': 'ConfigMap',
        'metadata': metadata('satori-archiver-config'),
        'data': {'storage.toml': storage_config},
    },
    {
        'apiVersion': 'v1',
        'kind': 'ConfigMap',
        'metadata': metadata('satori-event-processor-config'),
        'data': {'event-processor.toml': event_processor_config},
    },
    {
        'apiVersion': 'v1',
        'kind': 'Service',
        'metadata': metadata('satori-archiver'),
        'spec': {
            'selector': {'app': 'satori-archiver'},
            'ports': [{'name': 'http', 'port': 8000, 'targetPort': 8000}],
        },
    },
    {
        'apiVersion': 'apps/v1',
        'kind': 'Deployment',
        'metadata': metadata('satori-archiver'),
        'spec': {
            'replicas': 1,
            'selector': {'matchLabels': {'app': 'satori-archiver'}},
            'template': {
                'metadata': {'labels': {'app': 'satori-archiver'}},
                'spec': {
                    'containers': [
                        {
                            'name': 'satori-archiver',
                            'image': 'satori-archiver',
                            'env': [
                                {'name': 'STORAGE_CONFIG_FILE', 'value': '/config/storage.toml'},
                                {'name': 'API_ADDRESS', 'value': '0.0.0.0:8000'},
                                {'name': 'OBSERVABILITY_ADDRESS', 'value': '0.0.0.0:9090'},
                                {'name': 'AWS_ENDPOINT', 'value': 'http://garage:3900'},
                                {'name': 'AWS_ALLOW_HTTP', 'value': 'true'},
                                {'name': 'AWS_ACCESS_KEY_ID', 'value': garage_access_key},
                                {'name': 'AWS_SECRET_ACCESS_KEY', 'value': garage_secret_key},
                                {'name': 'AWS_REGION', 'value': garage_region},
                                {'name': 'AWS_DEFAULT_REGION', 'value': garage_region},
                            ],
                            'ports': [
                                {'name': 'http', 'containerPort': 8000},
                                {'name': 'metrics', 'containerPort': 9090},
                            ],
                            'volumeMounts': [
                                {'name': 'config', 'mountPath': '/config', 'readOnly': True},
                            ],
                        },
                    ],
                    'volumes': [
                        {'name': 'config', 'configMap': {'name': 'satori-archiver-config'}},
                    ],
                },
            },
        },
    },
    {
        'apiVersion': 'v1',
        'kind': 'Service',
        'metadata': metadata('satori-event-processor'),
        'spec': {
            'selector': {'app': 'satori-event-processor'},
            'ports': [{'name': 'http', 'port': 8000, 'targetPort': 8000}],
        },
    },
    {
        'apiVersion': 'apps/v1',
        'kind': 'Deployment',
        'metadata': metadata('satori-event-processor'),
        'spec': {
            'replicas': 1,
            'selector': {'matchLabels': {'app': 'satori-event-processor'}},
            'template': {
                'metadata': {'labels': {'app': 'satori-event-processor'}},
                'spec': {
                    'containers': [
                        {
                            'name': 'satori-event-processor',
                            'image': 'satori-event-processor',
                            'env': [
                                {
                                    'name': 'CONFIG_FILE',
                                    'value': '/config/event-processor.toml',
                                },
                                {'name': 'HTTP_SERVER_ADDRESS', 'value': '0.0.0.0:8000'},
                                {'name': 'OBSERVABILITY_ADDRESS', 'value': '0.0.0.0:9090'},
                            ],
                            'ports': [
                                {'name': 'http', 'containerPort': 8000},
                                {'name': 'metrics', 'containerPort': 9090},
                            ],
                            'volumeMounts': [
                                {'name': 'config', 'mountPath': '/config', 'readOnly': True},
                                {'name': 'state', 'mountPath': '/state'},
                            ],
                        },
                    ],
                    'volumes': [
                        {
                            'name': 'config',
                            'configMap': {'name': 'satori-event-processor-config'},
                        },
                        {'name': 'state', 'emptyDir': {}},
                    ],
                },
            },
        },
    },
]

if use_s3:
    garage_config = str(read_file(os.path.join(test_dir, 'garage.toml')))

    objects.extend([
        {
            'apiVersion': 'v1',
            'kind': 'ConfigMap',
            'metadata': metadata('garage-config'),
            'data': {'garage.toml': garage_config},
        },
        {
            'apiVersion': 'v1',
            'kind': 'Service',
            'metadata': metadata('garage'),
            'spec': {
                'selector': {'app': 'garage'},
                'ports': [{'name': 's3', 'port': 3900, 'targetPort': 3900}],
            },
        },
        {
            'apiVersion': 'apps/v1',
            'kind': 'Deployment',
            'metadata': metadata('garage'),
            'spec': {
                'replicas': 1,
                'selector': {'matchLabels': {'app': 'garage'}},
                'template': {
                    'metadata': {'labels': {'app': 'garage'}},
                    'spec': {
                        'containers': [
                            {
                                'name': 'garage',
                                'image': 'docker.io/dxflrs/garage:v2.4.1',
                                'args': [
                                    '/garage',
                                    '-c',
                                    '/config/garage.toml',
                                    'server',
                                    '--single-node',
                                    '--default-access-key',
                                ],
                                'env': [
                                    {
                                        'name': 'GARAGE_DEFAULT_ACCESS_KEY',
                                        'value': garage_access_key,
                                    },
                                    {
                                        'name': 'GARAGE_DEFAULT_SECRET_KEY',
                                        'value': garage_secret_key,
                                    },
                                    {
                                        'name': 'GARAGE_ALLOW_WORLD_READABLE_SECRETS',
                                        'value': 'true',
                                    },
                                    {
                                        'name': 'GARAGE_CONFIG_FILE',
                                        'value': '/config/garage.toml',
                                    },
                                ],
                                'ports': [{'name': 's3', 'containerPort': 3900}],
                                'volumeMounts': [
                                    {
                                        'name': 'config',
                                        'mountPath': '/config',
                                        'readOnly': True,
                                    },
                                    {'name': 'meta', 'mountPath': '/tmp/meta'},
                                    {'name': 'data', 'mountPath': '/tmp/data'},
                                ],
                            },
                        ],
                        'volumes': [
                            {'name': 'config', 'configMap': {'name': 'garage-config'}},
                            {'name': 'meta', 'emptyDir': {}},
                            {'name': 'data', 'emptyDir': {}},
                        ],
                    },
                },
            },
        },
    ])

# Serve the dummy HLS streams used as camera inputs from inside the cluster so
# that the event processor and archiver can fetch them without any host
# networking setup.
streams_dir = os.path.join(test_dir, 'streams')
if os.path.exists(streams_dir):
    for stream_path in sorted(listdir(streams_dir)):
        filename = os.path.basename(stream_path)
        if not filename.endswith('.m3u8'):
            continue

        stream_name = filename[:-len('.m3u8')]
        playlist = str(read_file(stream_path))

        segments = []
        for line in playlist.splitlines():
            stripped = line.strip()
            if stripped and not stripped.startswith('#'):
                segments.append(stripped)

        script = "#!/bin/sh\nset -eu\nmkdir -p /www\n"
        script += "cat > /www/stream.m3u8 <<'STREAM_EOF'\n"
        script += playlist
        if not playlist.endswith('\n'):
            script += '\n'
        script += 'STREAM_EOF\n'
        for segment in segments:
            script += "printf 'Dummy MPEG-TS segment\\n' > '/www/%s'\n" % segment
        script += 'exec httpd -f -p 8000 -h /www\n'

        resource_name = 'dummy-hls-' + stream_name
        script_config_map = resource_name + '-script'

        objects.extend([
            {
                'apiVersion': 'v1',
                'kind': 'ConfigMap',
                'metadata': metadata(script_config_map),
                'data': {'start.sh': script},
            },
            {
                'apiVersion': 'v1',
                'kind': 'Service',
                'metadata': metadata(resource_name),
                'spec': {
                    'selector': {'app': resource_name},
                    'ports': [{'name': 'http', 'port': 8000, 'targetPort': 8000}],
                },
            },
            {
                'apiVersion': 'apps/v1',
                'kind': 'Deployment',
                'metadata': metadata(resource_name),
                'spec': {
                    'replicas': 1,
                    'selector': {'matchLabels': {'app': resource_name}},
                    'template': {
                        'metadata': {'labels': {'app': resource_name}},
                        'spec': {
                            'containers': [
                                {
                                    'name': 'dummy-hls',
                                    'image': 'docker.io/library/busybox:1.36',
                                    'command': ['/bin/sh', '/scripts/start.sh'],
                                    'ports': [{'name': 'http', 'containerPort': 8000}],
                                    'volumeMounts': [
                                        {
                                            'name': 'scripts',
                                            'mountPath': '/scripts',
                                            'readOnly': True,
                                        },
                                        {'name': 'www', 'mountPath': '/www'},
                                    ],
                                },
                            ],
                            'volumes': [
                                {
                                    'name': 'scripts',
                                    'configMap': {'name': script_config_map},
                                },
                                {'name': 'www', 'emptyDir': {}},
                            ],
                        },
                    },
                },
            },
        ])

k8s_yaml(encode_yaml_stream(objects))

k8s_resource('satori-archiver', port_forwards=['8001:8000'])
k8s_resource('satori-event-processor', port_forwards=['8000:8000'])
if use_s3:
    k8s_resource('garage', port_forwards=['3900:3900'])
