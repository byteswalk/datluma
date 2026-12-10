//! 服务层：连接配置、密码、驱动注册表、会话、元数据缓存、执行策略。供 `datluma-api` 使用，自身不处理 HTTP。

pub mod ai;
mod archive;
mod backup;
mod backup_runs;
mod cell;
mod changes;
mod compare;
mod connimport;
mod datacompare;
mod design;
/// 文档导出（M4c）。
pub mod document;
mod erlocal;
mod export;
/// 测试用的假驱动，供本 crate 和 `datluma-api` 的测试使用（feature `testing`）。
#[cfg(any(test, feature = "testing"))]
pub mod fake;
mod fakedata;
mod favorite;
mod history;
mod import;
mod lint;
mod mask;
mod metadata;
mod migrate;
mod model;
mod namespace;
mod objects;
mod operator;
#[cfg(test)]
mod path_tests;
mod policy;
mod privilege;
mod profile;
mod proxy;
mod recycle;
mod registry;
mod secret;
mod service;
mod session;
mod source;
mod sqlfile;
mod store;
mod task;
mod tunnel;

pub use archive::{ArchiveEstimate, ArchiveProgress, ArchiveRecord, ArchiveRequest, ArchiveStage};
pub use backup::{BackupContent, BackupKit, BackupRequest, BackupTools, RestoreRequest, ToolInfo};
pub use backup_runs::{BackupCheck, BackupHasher, BackupOrigin, BackupRun, CliBackup};
pub use cell::CellRequest;
pub use changes::ChangeSet;
pub use compare::{
    CompareRequest, CompareResult, CompareSideRef, ModelWriteInfo, SyncPreview, SyncRequest, SyncStarted,
};
pub use connimport::{Candidate, ImportFile, ImportOutcome, PreviewRow, parse as parse_connections};
pub use datacompare::{
    DataCompareRequest, DataCompareResult, DataSide, DataSyncPreview, DataSyncRequest, RowDiffKind,
    RowSample, TableDataDiff,
};
pub use design::{
    DesignPreview, DesignRequest, DesignTable, DropTableRequest, PreviewStatement, RebuildInfo,
};
pub use erlocal::LocalEr;
pub use export::{
    EXPORT_LOB_LIMIT, ExportFormat, ExportManager, ExportOptions, ExportRequest, ExportSource, ExportState,
    ExportStatus, ExportWarnings, MAX_RUNNING_EXPORTS,
};
pub use fakedata::{
    AiFakeColumn, FakeBatchRequest, FakeBatchSuggestion, FakeBatchTable, FakeColumn, FakePreview,
    FakeRequest, Generator,
};
pub use favorite::{Favorite, FavoriteKind, FavoriteMove, FavoritePatch, NewFavorite};
pub use history::{
    DEFAULT_HISTORY_LIMIT, HISTORY_ENABLED_SETTING, HISTORY_LIMIT_SETTING, HistoryItem, HistoryLog,
    HistoryQuery, NewHistory,
};
pub use import::{
    ColumnMapping, DEFAULT_BATCH, EmptyAs, FileFormat, FileOptions, FilePreview, FileReader, FileRow,
    ImportRequest, NewColumn, NewTable, OnError, ReadWarnings, TextEncoding, Transaction, convert,
    infer_type, new_table, preview_file,
};
pub use lint::{
    ClauseMeta, CliLint, CliLintOutcome, CliLintSource, CommentFix, CommentFixRequest, CommentScript,
    LintRequest, LintRun, LintRunSummary, LintSource, LintTableRequest, ReportFormat, ReviewInput,
    RulesetSummary, ScriptInfo, WaiveInput,
};
pub use mask::{MaskKind, MaskedColumn, Masker, mask_text, mask_value};
pub use metadata::{METADATA_POOL_SIZE, MetadataCache, MetadataService, SearchHit};
pub use migrate::{
    AssessFormat, AssessmentRequest, DataOptions, MigrationEnd, MigrationMode, MigrationPhase, MigrationPlan,
    MigrationPreview, MigrationProgress, MigrationSummary, Mismatch, ObjectAction, ObjectKey, ObjectState,
    ObjectWork, ObjectsRun, ObjectsView, OtherObject, TableState, TableView, Verify,
};
pub use model::{
    DEFAULT_DIAGRAM, Diagram, DiagramDisplay, DiagramSummary, DiagramTable, DiagramTables, DiagramView,
    DiagramWarning, FileError, LogicalKey, ModelDatabase, ModelDesignPreview, ModelDesignRequest, ModelInfo,
    ModelStore, ModelSummary, ModelTableView, ModelWrite, NewModel, Position, RECENT_MODELS_SETTING,
    ReverseRequest, SchemaRenames, SchemaTables, TableEntry,
};
pub use namespace::{NamespacePreview, NamespaceRequest, Tablespace};
pub use objects::{DataOrder, GenerateKind, ObjectKind};
pub use operator::Operator;
pub use policy::{
    Decision, DefaultPolicy, ExecContext, ObjectRef, Operation, Outcome, Policy, StatementInfo,
    StatementKind, classify, referenced_tables,
};
pub use privilege::{
    Coverage, ObjectAccessReport, PrincipalPrivileges, PrivApplyResult, PrivPreview, PrivilegeOverview,
};
pub use profile::{Environment, Profile, ProfileInput};
pub use recycle::DropCheck;
pub use registry::{DriverRegistry, DriverStatus, ServerSummary};
pub use secret::{SecretBackend, SecretStatus, Secrets};
pub use service::{LANG_SETTING, Service};
pub use session::{
    ApplyFailure, ApplyOutcome, ExecRequest, SessionEvent, SessionId, SessionInfo, SessionManager,
    statement_at,
};
pub use source::{CredentialSource, ProfileSource};
pub use sqlfile::SqlFileRequest;
pub use store::{Store, default_data_dir};
pub use task::{
    ConfirmItem, FileSource, MAX_FAILURES, MAX_RUNNING_TASKS, TaskConfirm, TaskFailure, TaskKind,
    TaskManager, TaskPhase, TaskProgress, TaskState, TaskStatus, UploadInfo,
};
