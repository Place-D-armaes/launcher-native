use crate::instance::model::InstanceId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessStream {
    Stdout,
    Stderr,
}

#[derive(Debug, Clone)]
pub enum InstanceEvent {
    PreparingStart(InstanceId),
    Started {
        id: InstanceId,
        pid: u32,
    },
    LaunchFailed(InstanceId),
    Output {
        id: InstanceId,
        stream: ProcessStream,
        line: String,
    },
    Exited {
        id: InstanceId,
        code: Option<i32>,
    },
    SettingsChanged(InstanceId),
    OverviewChanged(InstanceId),
}
