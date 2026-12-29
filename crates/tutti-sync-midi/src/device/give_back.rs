//! The app's tempo map and loop on their way back after the following ended.

use tutti_sync::AppTransport;
use tutti_sync::tutti_timeline::tutti_tempo::TempoMap;
use tutti_sync::tutti_timeline::{At, Command, CommandError, CommandId, LoopRegion, Machine};
use tutti_sync::tutti_units::Frame;

use super::Giver;

/// What becomes of one of the two values given back.
#[derive(Debug, Default)]
enum GiveBack<T> {
    /// It is not queued yet. `latest` is the machine's latest command of its kind as the
    /// following ended: a newer one is the app's, and wins.
    Waits { value: T, latest: Option<CommandId> },
    /// It was queued under this number, and may still wait in the machine.
    Queued(CommandId),
    /// Nothing is to be given: there was no end, the app gave a newer one, or the machine
    /// refused it for good.
    #[default]
    Nothing,
}

impl<T: Clone> GiveBack<T> {
    fn value(&self) -> Option<&T> {
        match self {
            Self::Waits { value, .. } => Some(value),
            Self::Queued(_) | Self::Nothing => None,
        }
    }

    fn queued(&self) -> Option<CommandId> {
        match self {
            Self::Queued(id) => Some(*id),
            Self::Waits { .. } | Self::Nothing => None,
        }
    }

    /// Forgets a value that waits where the app has given a newer one, `now` being the
    /// machine's latest command of its kind.
    fn drop_superseded(&mut self, now: Option<CommandId>) {
        if matches!(self, Self::Waits { latest, .. } if *latest != now) {
            *self = Self::Nothing;
        }
    }

    /// Queues a value that waits. It goes on waiting where the queue is full, or, refused,
    /// where `blocker` still waits in the machine; any other refusal is final and is returned.
    fn queue(
        &mut self,
        command: impl FnOnce(T) -> Command,
        blocker: Option<CommandId>,
        giver: &mut Giver,
        machine: &mut Machine,
        from: Frame,
    ) -> Option<CommandError> {
        let Self::Waits { value, .. } = &*self else {
            return None;
        };
        match giver.queue(machine, command(value.clone()), from) {
            Ok(id) => *self = Self::Queued(id),
            Err(CommandError::Full(_)) => {}
            Err(_) if blocker.is_some_and(|id| machine.is_waiting(id)) => {}
            Err(error) => {
                *self = Self::Nothing;
                return Some(error);
            }
        }
        None
    }
}

#[derive(Debug, Default)]
pub(super) struct Restore {
    tempo: GiveBack<TempoMap>,
    region: GiveBack<Option<LoopRegion>>,
    /// What the machine refused for good, until a poll returns it.
    refused: Option<CommandError>,
}

impl Restore {
    /// All of `app` is to be given back.
    pub(super) fn new(app: &AppTransport, machine: &Machine) -> Self {
        Self {
            tempo: GiveBack::Waits {
                value: app.tempo_map.clone(),
                latest: machine.latest_tempo_command(),
            },
            region: GiveBack::Waits {
                value: app.loop_region,
                latest: machine.latest_loop_command(),
            },
            refused: None,
        }
    }

    /// Forgets what waits to be given back where the app has given a newer one.
    pub(super) fn drop_superseded(&mut self, machine: &Machine) {
        self.tempo.drop_superseded(machine.latest_tempo_command());
        self.region.drop_superseded(machine.latest_loop_command());
    }

    /// Queues what is still to be given back, as far as that can be done.
    pub(super) fn queue(&mut self, giver: &mut Giver, machine: &mut Machine, from: Frame) {
        self.drop_superseded(machine);
        let at = At::NextBlock;
        let tempo = |map| Command::Tempo { map, at };
        if let Some(error) = self.tempo.queue(tempo, None, giver, machine, from) {
            self.refused = Some(error);
        }
        // The loop waits for room behind the tempo map.
        if self.tempo.value().is_some() {
            return;
        }
        // It can be too short at the device's tempo, which is in force until the tempo map
        // given back is.
        let region = |region| Command::Loop { region, at };
        let blocker = self.tempo.queued();
        if let Some(error) = self.region.queue(region, blocker, giver, machine, from) {
            self.refused = Some(error);
        }
    }

    /// Whether nothing waits to be queued or to be told.
    pub(super) fn is_empty(&self) -> bool {
        self.refused.is_none() && self.tempo.value().is_none() && self.region.value().is_none()
    }

    /// Takes out what was refused, to tell it.
    pub(super) fn take_refused(&mut self) -> Option<CommandError> {
        self.refused.take()
    }

    /// The tempo map that is not queued yet.
    pub(super) fn tempo(&self) -> Option<&TempoMap> {
        self.tempo.value()
    }

    /// The loop that is not queued yet.
    pub(super) fn region(&self) -> Option<Option<LoopRegion>> {
        self.region.value().copied()
    }

    /// Whether `id` is the queued tempo map or loop.
    pub(super) fn has_queued(&self, id: CommandId) -> bool {
        self.tempo.queued() == Some(id) || self.region.queued() == Some(id)
    }
}
