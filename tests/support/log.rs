//! The tests' log capture. A Host logs from its MQTT tasks (the test's runtime threads) and from
//! each device worker's own thread, inside its `host` span (whose `root` field is the test's own
//! root) and, for a device, a span whose `instance` field names it. One global recorder, installed
//! once before any host starts, routes each event to the capture of the root it was logged under,
//! so tests running side by side in one binary never see one another's log.
//!
//! A `tell` carrying a `traceparent` runs under the kit's `bridge_operation` span, a *root* span
//! (remote parent). The recorder gives such a span the `root`/`instance` of the span current when
//! it was created, so what the tell logs still lands in its test's capture.
//!
//! Besides the per-root captures, every record of the process is kept once (`everything`), so a
//! canary search sees what the kit logged outside any host span too.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, Once, OnceLock};

use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;

/// One log event: its level, its `kind` (empty when it has none), and every field as text.
#[derive(Debug, Clone)]
pub struct Record {
    pub level: Level,
    /// The module it was logged in.
    pub target: String,
    pub kind: String,
    pub fields: BTreeMap<String, String>,
}

impl Record {
    /// The device the event was logged under, if any.
    pub fn instance(&self) -> Option<&str> {
        self.fields.get("@instance").or_else(|| self.fields.get("instance")).map(String::as_str)
    }

    pub fn field(&self, name: &str) -> Option<&str> {
        self.fields.get(name).map(String::as_str)
    }

    pub fn message(&self) -> &str {
        self.field("message").unwrap_or("")
    }

    /// Every field value joined, for a text search.
    pub fn text(&self) -> String {
        self.fields.values().cloned().collect::<Vec<_>>().join(" ")
    }
}

type Sinks = Mutex<HashMap<String, Arc<Mutex<Vec<Record>>>>>;

fn sinks() -> &'static Sinks {
    static SINKS: OnceLock<Sinks> = OnceLock::new();
    SINKS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Every record of the process, capped so a runaway cannot eat the memory.
fn everything_sink() -> &'static Mutex<Vec<Record>> {
    static ALL: OnceLock<Mutex<Vec<Record>>> = OnceLock::new();
    ALL.get_or_init(|| Mutex::new(Vec::new()))
}

const EVERYTHING_CAP: usize = 200_000;

fn install() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let _ = tracing::subscriber::set_global_default(tracing_subscriber::registry().with(Recorder));
    });
}

/// The log of the host whose root is `root`, from `start` until dropped.
pub struct Capture {
    root: String,
    records: Arc<Mutex<Vec<Record>>>,
}

impl Capture {
    pub fn start(root: &str) -> Capture {
        install();
        let records = Arc::new(Mutex::new(Vec::new()));
        sinks().lock().unwrap_or_else(|p| p.into_inner()).insert(root.to_owned(), records.clone());
        Capture { root: root.to_owned(), records }
    }

    pub fn records(&self) -> Vec<Record> {
        self.records.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// How many records so far, so a test can look only at what comes after.
    pub fn mark(&self) -> usize {
        self.records.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    pub fn since(&self, mark: usize) -> Vec<Record> {
        self.records().into_iter().skip(mark).collect()
    }

    /// The events so far that carry `kind`, about `instance` when given.
    pub fn of_kind(&self, kind: &str, instance: Option<&str>) -> Vec<Record> {
        self.records().into_iter().filter(|r| r.kind == kind && instance.is_none_or(|i| r.instance() == Some(i))).collect()
    }

    /// The records at `level` or above.
    pub fn at_least(&self, level: Level) -> Vec<Record> {
        self.records().into_iter().filter(|r| r.level <= level).collect()
    }

    /// Every record of the process so far, whichever root (or none) it was logged under.
    pub fn everything() -> Vec<Record> {
        everything_sink().lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        sinks().lock().unwrap_or_else(|p| p.into_inner()).remove(&self.root);
    }
}

struct Instance(String);
struct Root(String);
/// Every field a span carries, as given at creation and as later recorded. Folded into each event
/// logged under the span (as `span.<name>.<field>`) so a canary search sees span fields too.
#[derive(Default)]
struct SpanFields(BTreeMap<String, String>);

struct Recorder;

impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for Recorder {
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let mut fields = Fields::default();
        attrs.record(&mut fields);
        let Some(span) = ctx.span(id) else { return };
        {
            let named: BTreeMap<String, String> =
                fields.0.iter().map(|(k, v)| (format!("span.{}.{k}", span.name()), v.clone())).collect();
            span.extensions_mut().insert(SpanFields(named));
        }
        if let Some(instance) = fields.0.remove("instance") {
            span.extensions_mut().insert(Instance(instance));
        }
        if let Some(root) = fields.0.remove("root") {
            span.extensions_mut().insert(Root(root));
        }
        // A root span (no parent) created inside another span's scope inherits that scope's
        // root and instance: the kit's `bridge_operation` span is one.
        if attrs.parent().is_none() && !attrs.is_contextual() {
            let inherited = ctx.lookup_current().and_then(|current| {
                let scope: Vec<_> = current.scope().collect();
                let root = scope.iter().find_map(|s| s.extensions().get::<Root>().map(|r| r.0.clone()));
                let instance = scope.iter().find_map(|s| s.extensions().get::<Instance>().map(|i| i.0.clone()));
                root.map(|root| (root, instance))
            });
            if let Some((root, instance)) = inherited {
                let (has_root, has_instance) = {
                    let ext = span.extensions();
                    (ext.get::<Root>().is_some(), ext.get::<Instance>().is_some())
                };
                let mut ext = span.extensions_mut();
                if !has_root {
                    ext.insert(Root(root));
                }
                if let (false, Some(instance)) = (has_instance, instance) {
                    ext.insert(Instance(instance));
                }
            }
        }
    }

    fn on_record(&self, id: &Id, values: &tracing::span::Record<'_>, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(id) else { return };
        let mut fields = Fields::default();
        values.record(&mut fields);
        let name = span.name();
        let mut ext = span.extensions_mut();
        if let Some(existing) = ext.get_mut::<SpanFields>() {
            existing.0.extend(fields.0.into_iter().map(|(k, v)| (format!("span.{name}.{k}"), v)));
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        let spans: Vec<_> = ctx.event_scope(event).map(|scope| scope.into_iter().collect()).unwrap_or_default();
        let instance = spans.iter().find_map(|span| span.extensions().get::<Instance>().map(|i| i.0.clone()));
        let root = spans.iter().find_map(|span| span.extensions().get::<Root>().map(|r| r.0.clone()));
        if let Some(instance) = instance {
            fields.0.entry("@instance".to_owned()).or_insert(instance);
        }
        if let Some(root) = &root {
            fields.0.entry("@root".to_owned()).or_insert(root.clone());
        }
        for span in &spans {
            if let Some(carried) = span.extensions().get::<SpanFields>() {
                for (k, v) in &carried.0 {
                    fields.0.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
        }
        let kind = fields.0.get("kind").cloned().unwrap_or_default();
        let record = Record { level: *event.metadata().level(), target: event.metadata().target().to_owned(), kind, fields: fields.0 };
        {
            let mut all = everything_sink().lock().unwrap_or_else(|p| p.into_inner());
            if all.len() < EVERYTHING_CAP {
                all.push(record.clone());
            }
        }
        let Some(sink) = root.and_then(|root| sinks().lock().unwrap_or_else(|p| p.into_inner()).get(&root).cloned()) else {
            return;
        };
        sink.lock().unwrap_or_else(|p| p.into_inner()).push(record);
    }
}

#[derive(Default)]
struct Fields(BTreeMap<String, String>);

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}
