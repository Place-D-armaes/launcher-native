use crate::{
    account::event::AccountEvent,
    build::event::BuildEvent,
    data::registry::operation::message::OperationMessage,
    instance::{event::InstanceEvent, options::model::OptionUpdateMessage, scan::ScanMessage},
    java::model::JavaEvent,
};

#[derive(Debug, Clone)]
pub enum CoreEvent {
    Operation(OperationMessage),
    Option(OptionUpdateMessage),
    Scan(ScanMessage),
    Instance(InstanceEvent),
    Java(JavaEvent),
    Account(AccountEvent),
    Build(BuildEvent),
}

impl From<OperationMessage> for CoreEvent {
    fn from(value: OperationMessage) -> Self {
        CoreEvent::Operation(value)
    }
}

impl From<OptionUpdateMessage> for CoreEvent {
    fn from(value: OptionUpdateMessage) -> Self {
        CoreEvent::Option(value)
    }
}

impl From<ScanMessage> for CoreEvent {
    fn from(value: ScanMessage) -> Self {
        CoreEvent::Scan(value)
    }
}

impl From<InstanceEvent> for CoreEvent {
    fn from(value: InstanceEvent) -> Self {
        CoreEvent::Instance(value)
    }
}

impl From<JavaEvent> for CoreEvent {
    fn from(value: JavaEvent) -> Self {
        CoreEvent::Java(value)
    }
}

impl From<AccountEvent> for CoreEvent {
    fn from(value: AccountEvent) -> Self {
        CoreEvent::Account(value)
    }
}

impl From<BuildEvent> for CoreEvent {
    fn from(value: BuildEvent) -> Self {
        CoreEvent::Build(value)
    }
}
