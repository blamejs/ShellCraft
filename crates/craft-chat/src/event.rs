//! [`Event`]: one piece of a streamed reply.

use crate::reading::Reading;
use crate::request::Opaque;
use crate::usage::TokenUsage;

/// Why the model stopped.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum StopReason {
    /// The model finished its turn.
    EndTurn,
    /// The model stopped to have its tool calls run.
    ToolUse,
    /// The reply reached the output limit.
    MaxOutput,
    /// The model declined to answer.
    Refused,
    /// A reason this model does not name, as the provider wrote it.
    Other(String),
}

/// One piece of a streamed reply.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Text that follows the text before it.
    Text(String),
    /// The model started a tool call. `index` tells this call apart from the others of the same
    /// reply.
    ToolCallStart {
        /// The call's position in the reply.
        index: u32,
        /// The call's id.
        id: String,
        /// The tool's name.
        name: String,
    },
    /// More of a tool call's arguments, as JSON text that follows the text before it.
    ToolArguments {
        /// The call's position in the reply.
        index: u32,
        /// The next piece of the arguments.
        delta: String,
    },
    /// A tool call's arguments are complete.
    ToolCallEnd {
        /// The call's position in the reply.
        index: u32,
    },
    /// A reasoning block to keep and send back unchanged.
    Opaque(Opaque),
    /// The tokens the call used so far. A later usage event replaces an earlier one.
    Usage(TokenUsage),
    /// A limit reading carried by the response.
    Reading(Reading),
    /// The model stopped. It is the last event of a complete reply.
    Stop(StopReason),
}

impl Event {
    /// True for the events that are part of the reply itself. Once one of them has been
    /// delivered, a failure is [`CallError::BrokeAfterOutput`](crate::CallError::BrokeAfterOutput)
    /// and the call is not sent again.
    pub fn is_output(&self) -> bool {
        match self {
            Self::Text(_) | Self::ToolCallStart { .. } | Self::ToolArguments { .. } | Self::ToolCallEnd { .. } | Self::Opaque(_) => true,
            Self::Usage(_) | Self::Reading(_) | Self::Stop(_) => false,
        }
    }
}
