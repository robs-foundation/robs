//! Core domain models, scene graph, 2D transform math, layered settings,
//! property schemas, event bus, hotkeys, telemetry, atomic persistence,
//! and central [`StudioEngine`] for ROBS.

#![warn(missing_docs)]

pub mod engine;
pub mod error;
pub mod events;
pub mod hotkeys;
pub mod i18n;
pub mod ids;
pub mod persistence;
pub mod properties;
pub mod scene;
pub mod settings;
pub mod source;
pub mod telemetry;
pub mod transform;
pub mod types;

pub use crate::engine::{DEFAULT_UNDO_MAX_DEPTH, StudioEngine, UndoSnapshot, UndoStack};
pub use crate::error::{Result, RobsError};
pub use crate::events::{EngineEvent, EventBus, EventSubscription};
pub use crate::hotkeys::{
    HotkeyAction, HotkeyBinding, HotkeyRegistry, KeyCombination, KeyModifiers,
};
pub use crate::i18n::{UiLanguage, detect_system_language};
pub use crate::ids::{
    CanvasId, EncoderId, FilterId, OutputId, SceneId, SceneItemId, SourceId, TransitionId,
};
pub use crate::persistence::{
    AccessibilityConfig, AdvancedOutputConfig, AudioDeviceConfig, DockAreaPosition,
    DockLayoutConfig, DockPlacement, GlobalConfig, NetworkConfig, OutputMode, ProfileConfig,
    SCENE_COLLECTION_VERSION, SceneCollection, SimpleOutputConfig, StreamConfig, UiConfig,
    WebSocketConfig, load_json, load_toml, save_json_atomic, save_toml_atomic,
};
pub use crate::properties::{
    EditableListStyle, GroupStyle, ListOption, ListStyle, NumberStyle, PathStyle, Property,
    PropertyKind, PropertySchema, PropertySchemaBuilder, TextStyle,
};
pub use crate::scene::{ItemTransitionRef, OrderMove, Scene, SceneItem};
pub use crate::settings::{FontDesc, Settings};
pub use crate::source::{
    ActiveTransition, FilterRecord, SourceAudioSettings, SourceRecord, TBarReleaseOutcome,
    TBarState, TransitionRecord,
};
pub use crate::telemetry::{
    DEFAULT_STATS_WINDOW_NS, FrameStatsTracker, OutputTelemetry, TelemetrySnapshot,
};
pub use crate::transform::{
    Aabb, ComputedTransform, HandleKind, SnapConfig, SnapGuide, SnapResult, Transform2D,
    compute_resize_snap, compute_snap,
};
pub use crate::types::{
    AccessibilityPreset, AdvancedRecType, Alignment, AudioInfo, BlendMethod, BlendMode, BoundsType,
    ColorFormat, ColorRange, ColorSpace, Crop, DeinterlaceMode, FpsType, HotkeyFocusType, IpFamily,
    MediaState, MeterDecayRate, MonitoringType, PeakMeterType, ProcessPriority, ScaleType,
    SourceCaps, SourceKind, SpeakerLayout, SplitFileMode, TransitionScaleType, UiDensity,
    VideoInfo,
};
