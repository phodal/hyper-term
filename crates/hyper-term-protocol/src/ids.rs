use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

macro_rules! uuid_id {
    ($name:ident) => {
        #[derive(
            Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
        )]
        #[serde(transparent)]
        pub struct $name(pub Uuid);

        impl $name {
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }

            pub const fn from_uuid(value: Uuid) -> Self {
                Self(value)
            }

            pub const fn as_uuid(self) -> Uuid {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(formatter)
            }
        }

        impl From<Uuid> for $name {
            fn from(value: Uuid) -> Self {
                Self(value)
            }
        }
    };
}

uuid_id!(ArtifactId);
uuid_id!(EvidenceBundleId);
uuid_id!(BlockId);
uuid_id!(ClientId);
uuid_id!(EventId);
uuid_id!(HumanShellCommandId);
uuid_id!(InteractionId);
uuid_id!(InputLeaseId);
uuid_id!(ModelDisclosureId);
uuid_id!(OperationId);
uuid_id!(ReplayProposalId);
uuid_id!(RequestId);
uuid_id!(ResourceLeaseId);
uuid_id!(RunId);
uuid_id!(SandboxLeaseId);
uuid_id!(TaskId);
uuid_id!(TaskContractId);
uuid_id!(TerminalId);
uuid_id!(TerminalAttachmentId);
