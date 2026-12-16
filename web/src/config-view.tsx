import { useEffect, useState } from 'preact/hooks';
import { errorMessage, fetchConfig } from './api';
import type { ConfigResponse, PharusConfig } from './types';

type ScalarSectionKey =
  | 'detector'
  | 'output'
  | 'motion'
  | 'tracking'
  | 'supervision'
  | 'pipeline'
  | 'metrics'
  | 'index'
  | 'api';

interface SectionDefinition {
  key: ScalarSectionKey;
  title: string;
  description: string;
}

const SECTIONS: SectionDefinition[] = [
  {
    key: 'detector',
    title: 'Detector',
    description:
      'Model, backend, and preprocessing overrides. Unset optional fields are derived from the model at startup.',
  },
  {
    key: 'output',
    title: 'Output',
    description:
      'Saved JPEG naming, sidecars, raw frames, display, and disk safeguards.',
  },
  {
    key: 'motion',
    title: 'Motion gating',
    description: 'Optional motion gate before detector inference.',
  },
  {
    key: 'tracking',
    title: 'Object tracking',
    description: 'Optional per-camera IoU track matching and lifecycle events.',
  },
  {
    key: 'supervision',
    title: 'Supervision',
    description: 'Camera stall detection and periodic statistics logs.',
  },
  {
    key: 'pipeline',
    title: 'Pipeline',
    description: 'GStreamer pipeline timing.',
  },
  {
    key: 'metrics',
    title: 'Metrics',
    description: 'Optional Prometheus-style metrics endpoint.',
  },
  {
    key: 'index',
    title: 'SQLite index',
    description: 'Optional saved-frame and detection index.',
  },
  {
    key: 'api',
    title: 'API and UI',
    description: 'Read-only HTTP query API and embedded web UI.',
  },
];

const FIELD_LABELS: Record<ScalarSectionKey, Record<string, string>> = {
  detector: {
    backend: 'Backend',
    device: 'Device',
    model: 'Model',
    labels: 'Labels',
    score_threshold: 'Score threshold',
    shared_key: 'Shared key',
    input_width: 'Input width',
    input_height: 'Input height',
    decoder_mode: 'Decoder mode',
    output_order: 'Output order',
    output_type: 'Output type',
    output_scale: 'Output scale',
    output_zero_point: 'Output zero point',
    decoder_option3: 'Decoder option 3',
    gate_score_tensor: 'Gate score tensor',
    gate: 'Gate',
  },
  output: {
    root: 'Output root',
    jpeg_quality: 'JPEG quality',
    naming: 'Naming',
    display: 'Display',
    display_mode: 'Display mode',
    display_sink: 'Display sink',
    display_columns: 'Display columns',
    max_files_per_camera: 'Max files per camera',
    retention_days: 'Retention days',
    cooldown_seconds: 'Cooldown seconds',
    metadata: 'Metadata sidecars',
    label_filter: 'Label filter',
    raw_frames: 'Raw frames',
  },
  motion: {
    enabled: 'Enabled',
    analysis_width: 'Analysis width',
    analysis_height: 'Analysis height',
    pixel_threshold: 'Pixel threshold',
    min_changed_ratio: 'Min changed ratio',
    hold_seconds: 'Hold (s)',
    evaluation_interval_ms: 'Evaluation interval (ms)',
  },
  tracking: {
    enabled: 'Enabled',
    iou_threshold: 'IoU threshold',
    max_age: 'Max age (frames)',
    min_hits: 'Min hits',
    max_tracks: 'Max tracks',
  },
  supervision: {
    stall_timeout_seconds: 'Stall timeout (s)',
    stats_interval_seconds: 'Stats interval (s)',
  },
  pipeline: {
    compositor_latency_ms: 'Compositor latency (ms)',
  },
  metrics: {
    enabled: 'Enabled',
    bind: 'Bind',
    event_queue_capacity: 'Event queue capacity',
  },
  index: {
    enabled: 'Enabled',
    path: 'Path',
  },
  api: {
    enabled: 'Enabled',
    bind: 'Bind',
    max_connections: 'Max connections',
    request_timeout_ms: 'Request timeout (ms)',
    default_limit: 'Default page limit',
    max_limit: 'Max page limit',
    serve_images: 'Serve images',
    serve_ui: 'Serve UI',
  },
};

function formatValue(value: unknown): { text: string; unset: boolean } {
  if (value === null || value === undefined) {
    return { text: 'not set', unset: true };
  }
  if (typeof value === 'boolean') {
    return { text: value ? 'true' : 'false', unset: false };
  }
  if (Array.isArray(value)) {
    return {
      text: value.length > 0 ? value.map(String).join(', ') : 'none',
      unset: value.length === 0,
    };
  }
  return { text: String(value), unset: false };
}

function ConfigSectionCard({
  definition,
  values,
}: {
  definition: SectionDefinition;
  values: Record<string, unknown>;
}) {
  const labels = FIELD_LABELS[definition.key];
  const headingId = `config-${definition.key}`;
  return (
    <section className="config-card" aria-labelledby={headingId}>
      <div className="config-card-head">
        <h2 id={headingId}>{definition.title}</h2>
        <code className="config-toml-name">[{definition.key}]</code>
      </div>
      <p className="config-card-desc">{definition.description}</p>
      <dl className="kv-list">
        {Object.entries(values).map(([key, value]) => {
          const formatted = formatValue(value);
          return (
            <div className="kv-row" key={key}>
              <dt>
                <span>{labels[key] ?? key}</span>
                <code className="config-field-key">{key}</code>
              </dt>
              <dd className={formatted.unset ? 'config-value is-unset' : 'config-value'}>
                {formatted.text}
              </dd>
            </div>
          );
        })}
      </dl>
    </section>
  );
}

function CamerasCard({ config }: { config: PharusConfig }) {
  return (
    <section className="config-card config-card--wide" aria-labelledby="config-cameras">
      <div className="config-card-head">
        <h2 id="config-cameras">Cameras</h2>
        <code className="config-toml-name">[[cameras]]</code>
      </div>
      <p className="config-card-desc">
        One media pipeline and supervisor thread runs per camera. IDs are unique and used as
        output directory names.
      </p>
      <div className="config-table-wrap">
        <table className="det-table config-table">
          <thead>
            <tr>
              <th scope="col">ID</th>
              <th scope="col">URI</th>
              <th scope="col">Detect FPS</th>
              <th scope="col">Width</th>
              <th scope="col">Height</th>
              <th scope="col">Loop</th>
            </tr>
          </thead>
          <tbody>
            {config.cameras.map((camera) => (
              <tr key={camera.id}>
                <td>{camera.id}</td>
                <td className="config-uri">{camera.uri}</td>
                <td>{camera.detect_fps}</td>
                <td>{camera.width}</td>
                <td>{camera.height}</td>
                <td>{camera.loop ? 'true' : 'false'}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </section>
  );
}

export function ConfigView() {
  const [response, setResponse] = useState<ConfigResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [retryNonce, setRetryNonce] = useState(0);

  useEffect(() => {
    const controller = new AbortController();
    setLoading(true);
    setError(null);
    fetchConfig(controller.signal)
      .then((next) => {
        if (controller.signal.aborted) {
          return;
        }
        setResponse(next);
        setLoading(false);
      })
      .catch((requestError: unknown) => {
        if (controller.signal.aborted) {
          return;
        }
        setError(errorMessage(requestError));
        setLoading(false);
      });
    return () => controller.abort();
  }, [retryNonce]);

  const config = response?.config ?? null;

  return (
    <>
      <div className="title-strip">
        <div className="container title-strip-inner">
          <div className="title-group">
            <h1>Configuration</h1>
            <p>
              Effective startup configuration — read-only. Edit the TOML file and restart
              Pharus to change options.
            </p>
          </div>
          <span className="client-hint">GET /config</span>
        </div>
      </div>

      <main className="container main-wrap">
        {loading && !config ? (
          <div className="state-card" role="status">
            <h3>Loading configuration…</h3>
            <p>Reading the effective daemon configuration.</p>
          </div>
        ) : !config && error ? (
          <div className="state-card error-card" role="alert">
            <h3>Could not load configuration</h3>
            <p>{error}</p>
            <button
              type="button"
              className="btn btn-secondary"
              onClick={() => setRetryNonce((value) => value + 1)}
            >
              Retry
            </button>
          </div>
        ) : config ? (
          <div className="config-grid">
            {SECTIONS.map((definition) => (
              <ConfigSectionCard
                key={definition.key}
                definition={definition}
                values={config[definition.key] as unknown as Record<string, unknown>}
              />
            ))}
            <CamerasCard config={config} />
          </div>
        ) : null}
      </main>
    </>
  );
}
