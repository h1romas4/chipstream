//! Typed register-write callbacks and state tracking during sequencer playback.
//!
//! The callback registry maps typed observers and filters to dynamic chip
//! writes. Observers and state trackers receive original writes, while filters
//! transform writes before they reach a backend. Events are buffered for
//! delivery at their output-frame positions.

use std::any::TypeId;
use std::cell::{Cell, RefCell};
use std::sync::Arc;

use super::channel_mute::ChannelMutePolicy;
use crate::chip::ChipRegisterWrite;
use soundlog::chip::event::StateEvent;
use soundlog::chip::state::{
    C352State, ChipState, Es5503State, Ga20State, GbDmgState, Huc6280State, K051649State,
    K053260State, K054539State, MultiPcmState, NesApuState, PokeyState, Saa1099State, Sn76489State,
    Upd7759State, VsuState, WonderSwanState, X1010State, Y8950State, Ym2151State, Ym2203State,
    Ym2413State, Ym2608State, Ym2610bState, Ym2612State, Ym3526State, Ym3812State, Ymf262State,
    Ymf271State, Ymf278bState, Ymz280bState,
};
use soundlog::chip::{
    Ay8910Spec, C140Spec, C352Spec, Chip, Es5503Spec, Es5506U8Spec, Es5506U16Spec, Ga20Spec,
    GameGearPsgSpec, GbDmgSpec, Huc6280Spec, K053260Spec, K054539Spec, MultiPcmBankSpec,
    MultiPcmSpec, NesApuSpec, Okim6258Spec, Okim6295Spec, PokeySpec, PsgSpec, PwmSpec, QsoundSpec,
    Rf5c68U8Spec, Rf5c68U16Spec, Rf5c164U8Spec, Rf5c164U16Spec, Saa1099Spec, Scc1Spec, ScspSpec,
    SegaPcmSpec, Upd7759Spec, VsuSpec, WonderSwanRegSpec, WonderSwanSpec, X1010Spec, Y8950Spec,
    Ym2151Spec, Ym2203Spec, Ym2413Spec, Ym2608Spec, Ym2610Spec, Ym2612Spec, Ym3526Spec, Ym3812Spec,
    Ymf262Spec, Ymf271Spec, Ymf278bSpec, Ymz280bSpec,
};
use soundlog::vgm::command::Instance;

#[cfg(test)]
mod mute_tests {
    use super::*;
    use crate::sequencer::channel_mute::{
        ChannelMutePolicy, ChannelMuteTracker, StandardChannelMute,
    };

    #[derive(Default)]
    struct Policy(ChannelMuteTracker);

    impl ChannelMutePolicy for Policy {
        fn tracker(&self) -> &ChannelMuteTracker {
            &self.0
        }
        fn is_channel_muted(&self, chip: &Chip, instance: Instance, channel: u8) -> bool {
            *chip == Chip::Ym2151 && instance == Instance::Secondary && channel == 1
        }
    }

    #[test]
    fn channel_mute_runs_after_typed_filter_without_replacing_it() {
        let mut registry = CallbackRegistry::default();
        registry.set_channel_mute(Some(Arc::new(Policy::default())));
        registry.register_filter(|_, mut write: Ym2151Spec, _| {
            write.value = 0x79;
            write
        });
        let write = ChipRegisterWrite::Ym2151(Ym2151Spec {
            register: 8,
            value: 0x78,
        });
        assert_eq!(
            registry.filter_write(Instance::Secondary, write.clone(), 0),
            ChipRegisterWrite::Ym2151(Ym2151Spec {
                register: 8,
                value: 1
            })
        );
        assert_eq!(
            registry.filter_write(Instance::Primary, write, 0),
            ChipRegisterWrite::Ym2151(Ym2151Spec {
                register: 8,
                value: 0x79
            })
        );
        registry.set_channel_mute(None);
        let write = ChipRegisterWrite::Ym2151(Ym2151Spec {
            register: 8,
            value: 0,
        });
        assert_eq!(
            registry.filter_write(Instance::Secondary, write, 0),
            ChipRegisterWrite::Ym2151(Ym2151Spec {
                register: 8,
                value: 0x79
            })
        );
    }

    #[test]
    fn channel_mute_tracker_observes_writes_modified_by_typed_filter() {
        let mut registry = CallbackRegistry::default();
        let policy = Arc::new(Policy::default());
        registry.set_channel_mute(Some(policy.clone()));
        registry.register_filter(|_, mut write: Ymf262Spec, _| {
            write.value = 1;
            write
        });
        registry.filter_write(
            Instance::Secondary,
            ChipRegisterWrite::Ymf262(Ymf262Spec {
                port: 1,
                register: 4,
                value: 0,
            }),
            0,
        );
        assert_eq!(
            policy
                .0
                .channel_group(&Chip::Ymf262, Instance::Secondary, 0),
            Some(9)
        );
        assert_eq!(
            policy.0.channel_group(&Chip::Ymf262, Instance::Primary, 0),
            Some(1)
        );
    }

    #[test]
    fn standard_channel_mute_changes_sequencer_write_filtering() {
        let mut registry = CallbackRegistry::default();
        let policy = Arc::new(StandardChannelMute::default());
        registry.set_channel_mute(Some(policy.clone()));
        let write = ChipRegisterWrite::Ym2151(Ym2151Spec {
            register: 8,
            value: 0x79,
        });
        assert!(policy.set_muted(&Chip::Ym2151, Instance::Secondary, 1, true));
        assert_eq!(
            registry.filter_write(Instance::Secondary, write.clone(), 0),
            ChipRegisterWrite::Ym2151(Ym2151Spec {
                register: 8,
                value: 1
            })
        );
        assert_eq!(
            registry.filter_write(Instance::Primary, write.clone(), 0),
            write
        );
        assert!(policy.set_soloed(&Chip::Ym2151, Instance::Secondary, 1, true));
        assert_eq!(
            registry.filter_write(Instance::Secondary, write.clone(), 0),
            write
        );
    }
}

mod private {
    pub trait WriteCallbackSealed {}
    pub trait StateTrackerSealed {}
}

/// A chip-write specification accepted by [`super::VgmSequencer::on_write`].
///
/// The callback receives the instance, typed write, absolute output-frame
/// position, and optional state changes. A callback can be registered for
/// each write specification supported by chipstream.
pub trait VgmWriteCallbackTarget: private::WriteCallbackSealed + Sized + 'static {
    /// Check whether a dynamic write has this specification's variant.
    #[doc(hidden)]
    fn matches(write: &ChipRegisterWrite) -> bool;

    /// Clone this specification from a matching dynamic write.
    #[doc(hidden)]
    fn from_write(write: &ChipRegisterWrite) -> Option<Self>;

    /// Wrap this specification in its dynamic write variant.
    #[doc(hidden)]
    fn into_write(self) -> ChipRegisterWrite;
}

macro_rules! impl_write_callback_target {
    ($spec:ty, $variant:ident) => {
        impl private::WriteCallbackSealed for $spec {}

        impl VgmWriteCallbackTarget for $spec {
            /// Test whether a dynamic write has this specification's variant.
            fn matches(write: &ChipRegisterWrite) -> bool {
                matches!(write, ChipRegisterWrite::$variant(_))
            }

            /// Clone this specification from a matching dynamic write.
            fn from_write(write: &ChipRegisterWrite) -> Option<Self> {
                match write {
                    ChipRegisterWrite::$variant(spec) => Some(spec.clone()),
                    _ => None,
                }
            }

            /// Wrap this specification in its dynamic write variant.
            fn into_write(self) -> ChipRegisterWrite {
                ChipRegisterWrite::$variant(self)
            }
        }
    };
}

impl_write_callback_target!(PsgSpec, Psg);
impl_write_callback_target!(Ay8910Spec, Ay8910);
impl_write_callback_target!(GameGearPsgSpec, GameGearPsg);
impl_write_callback_target!(SegaPcmSpec, SegaPcm);
impl_write_callback_target!(C140Spec, C140);
impl_write_callback_target!(C352Spec, C352);
impl_write_callback_target!(Es5503Spec, Es5503);
impl_write_callback_target!(ScspSpec, Scsp);
impl_write_callback_target!(Es5506U8Spec, Es5506U8);
impl_write_callback_target!(Es5506U16Spec, Es5506U16);
impl_write_callback_target!(Ga20Spec, Ga20);
impl_write_callback_target!(GbDmgSpec, GbDmg);
impl_write_callback_target!(VsuSpec, Vsu);
impl_write_callback_target!(WonderSwanSpec, WonderSwan);
impl_write_callback_target!(WonderSwanRegSpec, WonderSwanReg);
impl_write_callback_target!(K053260Spec, K053260);
impl_write_callback_target!(K054539Spec, K054539);
impl_write_callback_target!(X1010Spec, X1010);
impl_write_callback_target!(Ymz280bSpec, Ymz280b);
impl_write_callback_target!(MultiPcmSpec, MultiPcm);
impl_write_callback_target!(MultiPcmBankSpec, MultiPcmBank);
impl_write_callback_target!(NesApuSpec, NesApu);
impl_write_callback_target!(Upd7759Spec, Upd7759);
impl_write_callback_target!(PwmSpec, Pwm);
impl_write_callback_target!(QsoundSpec, Qsound);
impl_write_callback_target!(Rf5c68U8Spec, Rf5c68U8);
impl_write_callback_target!(Rf5c68U16Spec, Rf5c68U16);
impl_write_callback_target!(Rf5c164U8Spec, Rf5c164U8);
impl_write_callback_target!(Rf5c164U16Spec, Rf5c164U16);
impl_write_callback_target!(Saa1099Spec, Saa1099);
impl_write_callback_target!(Scc1Spec, Scc1);
impl_write_callback_target!(Huc6280Spec, Huc6280);
impl_write_callback_target!(PokeySpec, Pokey);
impl_write_callback_target!(Okim6258Spec, Okim6258);
impl_write_callback_target!(Okim6295Spec, Okim6295);
impl_write_callback_target!(Ym2413Spec, Ym2413);
impl_write_callback_target!(Ym2151Spec, Ym2151);
impl_write_callback_target!(Ym2203Spec, Ym2203);
impl_write_callback_target!(Ym3812Spec, Ym3812);
impl_write_callback_target!(Ym3526Spec, Ym3526);
impl_write_callback_target!(Y8950Spec, Y8950);
impl_write_callback_target!(Ym2612Spec, Ym2612);
impl_write_callback_target!(Ym2608Spec, Ym2608);
impl_write_callback_target!(Ym2610Spec, Ym2610);
impl_write_callback_target!(Ymf262Spec, Ymf262);
impl_write_callback_target!(Ymf278bSpec, Ymf278b);
impl_write_callback_target!(Ymf271Spec, Ymf271);

/// Supported sound-chip state types for [`VgmSequencer::track_state`].
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VgmStateTrackerKind {
    Sn76489,
    Saa1099,
    K051649,
    Huc6280,
    Pokey,
    Ga20,
    GbDmg,
    WonderSwan,
    Vsu,
    C352,
    Es5503,
    K053260,
    K054539,
    X1010,
    Ymz280b,
    MultiPcm,
    NesApu,
    Upd7759,
    Ym2151,
    Ym2203,
    Ym2413,
    Ym2608,
    Ym2610b,
    Ym2612,
    Ym3526,
    Y8950,
    Ym3812,
    Ymf262,
    Ymf271,
    Ymf278b,
}

/// A soundlog state type supported by sequencer event tracking.
pub trait VgmStateTracker: private::StateTrackerSealed + 'static {
    #[doc(hidden)]
    const KIND: VgmStateTrackerKind;
}

macro_rules! impl_state_tracker {
    ($state:ty, $kind:ident) => {
        impl private::StateTrackerSealed for $state {}

        impl VgmStateTracker for $state {
            const KIND: VgmStateTrackerKind = VgmStateTrackerKind::$kind;
        }
    };
}

impl_state_tracker!(Sn76489State, Sn76489);
impl_state_tracker!(Saa1099State, Saa1099);
impl_state_tracker!(K051649State, K051649);
impl_state_tracker!(Huc6280State, Huc6280);
impl_state_tracker!(PokeyState, Pokey);
impl_state_tracker!(Ga20State, Ga20);
impl_state_tracker!(GbDmgState, GbDmg);
impl_state_tracker!(WonderSwanState, WonderSwan);
impl_state_tracker!(VsuState, Vsu);
impl_state_tracker!(C352State, C352);
impl_state_tracker!(Es5503State, Es5503);
impl_state_tracker!(K053260State, K053260);
impl_state_tracker!(K054539State, K054539);
impl_state_tracker!(X1010State, X1010);
impl_state_tracker!(Ymz280bState, Ymz280b);
impl_state_tracker!(MultiPcmState, MultiPcm);
impl_state_tracker!(NesApuState, NesApu);
impl_state_tracker!(Upd7759State, Upd7759);
impl_state_tracker!(Ym2151State, Ym2151);
impl_state_tracker!(Ym2203State, Ym2203);
impl_state_tracker!(Ym2413State, Ym2413);
impl_state_tracker!(Ym2608State, Ym2608);
impl_state_tracker!(Ym2610bState, Ym2610b);
impl_state_tracker!(Ym2612State, Ym2612);
impl_state_tracker!(Ym3526State, Ym3526);
impl_state_tracker!(Y8950State, Y8950);
impl_state_tracker!(Ym3812State, Ym3812);
impl_state_tracker!(Ymf262State, Ymf262);
impl_state_tracker!(Ymf271State, Ymf271);
impl_state_tracker!(Ymf278bState, Ymf278b);

/// Maximum number of callback events buffered ahead of returned PCM.
pub(super) const MAX_PENDING_EVENTS: usize = 4096;

#[derive(Clone)]
/// Original chip write and any tracked state changes awaiting delivery.
pub(super) struct PendingWriteEvent {
    /// Target chip instance.
    pub instance: Instance,
    /// Unfiltered write observed by callbacks.
    pub write: ChipRegisterWrite,
    /// State changes generated from the original write, if tracking is enabled.
    pub state_events: Option<Vec<StateEvent>>,
}

/// Type-erased callback registered for a write specification.
trait WriteCallback {
    /// Identify the callback's concrete write specification.
    fn target_type_id(&self) -> TypeId;
    /// Check whether this callback accepts a dynamic write.
    fn matches(&self, write: &ChipRegisterWrite) -> bool;
    /// Report whether the callback only tracks state changes.
    fn state_only(&self) -> bool;
    /// Invoke the callback with the typed write and any state events.
    fn call(
        &mut self,
        instance: Instance,
        write: &ChipRegisterWrite,
        sample: usize,
        state_events: Option<Vec<StateEvent>>,
    );
}

/// Adapts a typed user callback to the dynamic callback registry.
struct TypedWriteCallback<C, F> {
    callback: F,
    state_only: bool,
    _target: std::marker::PhantomData<fn() -> C>,
}

/// Type-erased filter registered for a write specification.
trait WriteFilter {
    /// Identify the filter's concrete write specification.
    fn target_type_id(&self) -> TypeId;
    /// Check whether this filter accepts a dynamic write.
    fn matches(&self, write: &ChipRegisterWrite) -> bool;
    /// Transform a matching dynamic write.
    fn apply(
        &mut self,
        instance: Instance,
        write: &ChipRegisterWrite,
        frame: usize,
    ) -> ChipRegisterWrite;
}

/// Adapts a typed user filter to the dynamic filter registry.
struct TypedWriteFilter<C, F> {
    filter: F,
    _target: std::marker::PhantomData<fn() -> C>,
}

impl<C, F> WriteFilter for TypedWriteFilter<C, F>
where
    C: VgmWriteCallbackTarget,
    F: FnMut(Instance, C, usize) -> C,
{
    /// Identify the filter's target write type.
    fn target_type_id(&self) -> TypeId {
        TypeId::of::<C>()
    }

    /// Check whether the typed filter accepts this write.
    fn matches(&self, write: &ChipRegisterWrite) -> bool {
        C::matches(write)
    }

    /// Apply the typed filter and convert its result back to a dynamic write.
    fn apply(
        &mut self,
        instance: Instance,
        write: &ChipRegisterWrite,
        frame: usize,
    ) -> ChipRegisterWrite {
        (self.filter)(
            instance,
            C::from_write(write).expect("matching write type"),
            frame,
        )
        .into_write()
    }
}

impl<C, F> WriteCallback for TypedWriteCallback<C, F>
where
    C: VgmWriteCallbackTarget,
    F: FnMut(Instance, C, usize, Option<Vec<StateEvent>>),
{
    /// Identify the callback's target write type.
    fn target_type_id(&self) -> TypeId {
        TypeId::of::<C>()
    }

    /// Check whether the typed callback accepts this write.
    fn matches(&self, write: &ChipRegisterWrite) -> bool {
        C::matches(write)
    }

    /// Report whether this callback is registered only for state tracking.
    fn state_only(&self) -> bool {
        self.state_only
    }

    /// Invoke the callback after converting the dynamic write to its type.
    fn call(
        &mut self,
        instance: Instance,
        write: &ChipRegisterWrite,
        sample: usize,
        state_events: Option<Vec<StateEvent>>,
    ) {
        if let Some(spec) = C::from_write(write) {
            (self.callback)(instance, spec, sample, state_events);
        }
    }
}

/// Registered callbacks and filters, keyed by write type.
pub(super) struct CallbackRegistry<'a> {
    /// Observers invoked when queued events are delivered.
    callbacks: Vec<Box<dyn WriteCallback + 'a>>,
    /// Filters invoked immediately before applying writes.
    filters: RefCell<Vec<Box<dyn WriteFilter + 'a>>>,
    channel_mute: Option<Arc<dyn ChannelMutePolicy>>,
    /// Whether a state-only event was dropped because the queue was full.
    state_overflow: Cell<bool>,
}

impl Default for CallbackRegistry<'_> {
    /// Create an empty callback registry.
    fn default() -> Self {
        Self {
            callbacks: Vec::new(),
            filters: RefCell::new(Vec::new()),
            channel_mute: None,
            state_overflow: Cell::new(false),
        }
    }
}

impl<'a> CallbackRegistry<'a> {
    /// Apply the registered filter for a write, if present.
    pub(super) fn filter_write(
        &self,
        instance: Instance,
        write: ChipRegisterWrite,
        frame: usize,
    ) -> ChipRegisterWrite {
        let write = match self
            .filters
            .borrow_mut()
            .iter_mut()
            .find(|filter| filter.matches(&write))
        {
            Some(filter) => filter.apply(instance, &write, frame),
            None => write,
        };
        match &self.channel_mute {
            Some(policy) => {
                policy
                    .tracker()
                    .filter_write(instance, write, |chip, instance, channel| {
                        policy.is_channel_muted(chip, instance, channel)
                    })
            }
            None => write,
        }
    }

    pub(super) fn set_channel_mute(&mut self, policy: Option<Arc<dyn ChannelMutePolicy>>) {
        self.channel_mute = policy;
    }

    /// Install a filter, replacing the previous filter for the same type.
    pub(super) fn register_filter<C, F>(&mut self, filter: F)
    where
        C: VgmWriteCallbackTarget,
        F: FnMut(Instance, C, usize) -> C + 'a,
    {
        let filters = self.filters.get_mut();
        filters.retain(|registered| registered.target_type_id() != TypeId::of::<C>());
        filters.push(Box::new(TypedWriteFilter::<C, F> {
            filter,
            _target: std::marker::PhantomData,
        }));
    }

    /// Check whether a typed callback is registered for this write.
    pub(super) fn has_callback(&self, write: &ChipRegisterWrite) -> bool {
        self.callbacks
            .iter()
            .any(|callback| callback.matches(write))
    }

    /// Check whether an observer accepts this write and its state events.
    pub(super) fn accepts(&self, write: &ChipRegisterWrite, events: Option<&[StateEvent]>) -> bool {
        self.callbacks
            .iter()
            .find(|callback| callback.matches(write))
            .is_some_and(|callback| {
                !callback.state_only() || events.is_some_and(|events| !events.is_empty())
            })
    }

    /// Mark and permit dropping an overflowing state-only event.
    pub(super) fn drop_overflowing_state(&self, write: &ChipRegisterWrite) -> bool {
        let state_only = self
            .callbacks
            .iter()
            .find(|callback| callback.matches(write))
            .is_some_and(|callback| callback.state_only());
        if state_only {
            self.state_overflow.set(true);
        }
        state_only
    }

    /// Return and clear the state-event overflow flag.
    pub(super) fn take_state_overflow(&self) -> bool {
        self.state_overflow.replace(false)
    }

    /// Deliver an event to the matching callback at its output-frame position.
    pub(super) fn dispatch(&mut self, event: PendingWriteEvent, sample: usize) {
        if let Some(callback) = self
            .callbacks
            .iter_mut()
            .find(|callback| callback.matches(&event.write))
        {
            callback.call(event.instance, &event.write, sample, event.state_events);
        }
    }

    /// Install a callback, replacing any previous callback for the same type.
    pub(super) fn register<C, F>(&mut self, callback: F, state_only: bool)
    where
        C: VgmWriteCallbackTarget,
        F: FnMut(Instance, C, usize, Option<Vec<StateEvent>>) + 'a,
    {
        self.callbacks
            .retain(|registered| registered.target_type_id() != TypeId::of::<C>());
        self.callbacks.push(Box::new(TypedWriteCallback::<C, F> {
            callback,
            state_only,
            _target: std::marker::PhantomData,
        }));
    }
}

#[derive(Clone)]
/// Concrete chip-state tracker stored by a sequencer voice.
pub(super) enum Tracker {
    Sn76489(Sn76489State),
    Saa1099(Saa1099State),
    K051649(K051649State),
    Huc6280(Huc6280State),
    Pokey(PokeyState),
    Ga20(Ga20State),
    GbDmg(GbDmgState),
    WonderSwan(WonderSwanState),
    Vsu(VsuState),
    C352(C352State),
    Es5503(Es5503State),
    K053260(K053260State),
    K054539(K054539State),
    X1010(X1010State),
    Ymz280b(Ymz280bState),
    MultiPcm(MultiPcmState),
    NesApu(NesApuState),
    Upd7759(Upd7759State),
    Ym2151(Ym2151State),
    Ym2203(Ym2203State),
    Ym2413(Ym2413State),
    Ym2608(Ym2608State),
    Ym2610b(Ym2610bState),
    Ym2612(Ym2612State),
    Ym3526(Ym3526State),
    Y8950(Y8950State),
    Ym3812(Ym3812State),
    Ymf262(Ymf262State),
    Ymf271(Box<Ymf271State>),
    Ymf278b(Ymf278bState),
}

impl Tracker {
    /// Update the selected chip state and return any resulting state events.
    pub(super) fn on_register_write(
        &mut self,
        port: u8,
        register: u8,
        value: u8,
    ) -> Option<Vec<StateEvent>> {
        match self {
            Self::Sn76489(state) if register == 0 => state.on_register_write(register, value),
            Self::Sn76489(_) => None,
            Self::Saa1099(state) => state.on_register_write(register, value),
            Self::K051649(state)
                if (port == 1 && register < 10) || (port == 2 && register < 5) || port == 3 =>
            {
                let (register, value) =
                    K051649State::map_vgm_to_k051649_register(port, register, value);
                state.on_register_write(register, value)
            }
            Self::K051649(_) => None,
            Self::Huc6280(state) => state.on_register_write(register, value),
            Self::Pokey(state) => state.on_register_write(register & 15, value),
            Self::Ga20(state) => state.on_register_write(register & 31, value),
            Self::GbDmg(state) => {
                let (register, value) = GbDmgState::map_vgm_to_gbdmg_register(register, value);
                state.on_register_write(register, value)
            }
            Self::WonderSwan(_) => unreachable!("WonderSwan writes are handled separately"),
            Self::Vsu(state) => {
                let (register, value) =
                    VsuState::map_vgm_to_vsu_register(u16::from_be_bytes([port, register]), value);
                state.on_register_write(register, value)
            }
            Self::K053260(state) => state.on_register_write(register & 63, value),
            Self::K054539(state) => {
                state.on_register_write(u16::from_be_bytes([port, register]), value)
            }
            Self::X1010(state) => {
                state.on_register_write(u16::from_be_bytes([port, register]), value)
            }
            Self::Ymz280b(state) => state.on_register_write(register, value),
            Self::MultiPcm(state) => state.on_register_write(register, value),
            Self::NesApu(state) => state.on_register_write(register, value),
            Self::Upd7759(state) => state.on_register_write(register, value),
            Self::C352(state) => {
                state.on_register_write(u16::from_be_bytes([port, register]), u16::from(value))
            }
            Self::Es5503(state) => {
                state.on_register_write(u16::from_be_bytes([port, register]), value)
            }
            Self::Ym2151(state) => state.on_register_write(register, value),
            Self::Ym2203(state) => state.on_register_write(register, value),
            Self::Ym2413(state) => state.on_register_write(register, value),
            Self::Ym2608(state) => {
                state.set_port(port);
                state.on_register_write(register, value)
            }
            Self::Ym2610b(state) => {
                state.set_port(port);
                state.on_register_write(register, value)
            }
            Self::Ym2612(state) => {
                state.set_port(port);
                state.on_register_write(register, value)
            }
            Self::Ym3526(state) => state.on_register_write(register, value),
            Self::Y8950(state) => state.on_register_write(register, value),
            Self::Ym3812(state) => state.on_register_write(register, value),
            Self::Ymf262(state) => {
                state.set_port(port);
                state.on_register_write(register, value)
            }
            Self::Ymf271(state) => {
                state.set_port(port);
                state.on_register_write(register, value)
            }
            Self::Ymf278b(state) => {
                state.set_port(port);
                state.on_register_write(register, value)
            }
        }
    }
}

/// Map a tracker kind to the chip instance it observes.
pub(super) fn tracker_chip(kind: VgmStateTrackerKind) -> Chip {
    match kind {
        VgmStateTrackerKind::Sn76489 => Chip::Sn76489,
        VgmStateTrackerKind::Saa1099 => Chip::Saa1099,
        VgmStateTrackerKind::K051649 => Chip::K051649,
        VgmStateTrackerKind::Huc6280 => Chip::Huc6280,
        VgmStateTrackerKind::Pokey => Chip::Pokey,
        VgmStateTrackerKind::Ga20 => Chip::Ga20,
        VgmStateTrackerKind::GbDmg => Chip::GbDmg,
        VgmStateTrackerKind::WonderSwan => Chip::WonderSwan,
        VgmStateTrackerKind::Vsu => Chip::Vsu,
        VgmStateTrackerKind::C352 => Chip::C352,
        VgmStateTrackerKind::Es5503 => Chip::Es5503,
        VgmStateTrackerKind::K053260 => Chip::K053260,
        VgmStateTrackerKind::K054539 => Chip::K054539,
        VgmStateTrackerKind::X1010 => Chip::X1010,
        VgmStateTrackerKind::Ymz280b => Chip::Ymz280b,
        VgmStateTrackerKind::MultiPcm => Chip::MultiPcm,
        VgmStateTrackerKind::NesApu => Chip::NesApu,
        VgmStateTrackerKind::Upd7759 => Chip::Upd7759,
        VgmStateTrackerKind::Ym2151 => Chip::Ym2151,
        VgmStateTrackerKind::Ym2203 => Chip::Ym2203,
        VgmStateTrackerKind::Ym2413 => Chip::Ym2413,
        VgmStateTrackerKind::Ym2608 => Chip::Ym2608,
        VgmStateTrackerKind::Ym2610b => Chip::Ym2610b,
        VgmStateTrackerKind::Ym2612 => Chip::Ym2612,
        VgmStateTrackerKind::Ym3526 => Chip::Ym3526,
        VgmStateTrackerKind::Y8950 => Chip::Y8950,
        VgmStateTrackerKind::Ym3812 => Chip::Ym3812,
        VgmStateTrackerKind::Ymf262 => Chip::Ymf262,
        VgmStateTrackerKind::Ymf271 => Chip::Ymf271,
        VgmStateTrackerKind::Ymf278b => Chip::Ymf278b,
    }
}

/// Create a chip-specific state tracker at the given clock.
pub(super) fn tracker(
    kind: VgmStateTrackerKind,
    clock: f32,
    sn_flags: soundlog::vgm::header::Sn76489Flags,
) -> Tracker {
    match kind {
        VgmStateTrackerKind::Sn76489 => Tracker::Sn76489(Sn76489State::with_config(
            clock,
            sn_flags.clock_divider_8,
            sn_flags.frequency_0_is_400,
        )),
        VgmStateTrackerKind::Saa1099 => Tracker::Saa1099(Saa1099State::new(clock)),
        VgmStateTrackerKind::K051649 => Tracker::K051649(K051649State::new(clock)),
        VgmStateTrackerKind::Huc6280 => Tracker::Huc6280(Huc6280State::new(clock)),
        VgmStateTrackerKind::Pokey => Tracker::Pokey(PokeyState::new(clock)),
        VgmStateTrackerKind::Ga20 => Tracker::Ga20(Ga20State::new(clock)),
        VgmStateTrackerKind::GbDmg => Tracker::GbDmg(GbDmgState::new(clock)),
        VgmStateTrackerKind::WonderSwan => Tracker::WonderSwan(WonderSwanState::new(clock)),
        VgmStateTrackerKind::Vsu => Tracker::Vsu(VsuState::new(clock)),
        VgmStateTrackerKind::C352 => Tracker::C352(C352State::new(clock)),
        VgmStateTrackerKind::Es5503 => Tracker::Es5503(Es5503State::new(clock)),
        VgmStateTrackerKind::K053260 => Tracker::K053260(K053260State::new(clock)),
        VgmStateTrackerKind::K054539 => Tracker::K054539(K054539State::new(clock)),
        VgmStateTrackerKind::X1010 => Tracker::X1010(X1010State::new(clock)),
        VgmStateTrackerKind::Ymz280b => Tracker::Ymz280b(Ymz280bState::new(clock)),
        VgmStateTrackerKind::MultiPcm => Tracker::MultiPcm(MultiPcmState::new(clock)),
        VgmStateTrackerKind::NesApu => Tracker::NesApu(NesApuState::new(clock)),
        VgmStateTrackerKind::Upd7759 => Tracker::Upd7759(Upd7759State::new(clock)),
        VgmStateTrackerKind::Ym2151 => Tracker::Ym2151(Ym2151State::new(clock)),
        VgmStateTrackerKind::Ym2203 => Tracker::Ym2203(Ym2203State::new(clock)),
        VgmStateTrackerKind::Ym2413 => Tracker::Ym2413(Ym2413State::new(clock)),
        VgmStateTrackerKind::Ym2608 => Tracker::Ym2608(Ym2608State::new(clock)),
        VgmStateTrackerKind::Ym2610b => Tracker::Ym2610b(Ym2610bState::new(clock)),
        VgmStateTrackerKind::Ym2612 => Tracker::Ym2612(Ym2612State::new(clock)),
        VgmStateTrackerKind::Ym3526 => Tracker::Ym3526(Ym3526State::new(clock)),
        VgmStateTrackerKind::Y8950 => Tracker::Y8950(Y8950State::new(clock)),
        VgmStateTrackerKind::Ym3812 => Tracker::Ym3812(Ym3812State::new(clock)),
        VgmStateTrackerKind::Ymf262 => Tracker::Ymf262(Ymf262State::new(clock)),
        VgmStateTrackerKind::Ymf271 => Tracker::Ymf271(Box::new(Ymf271State::new(clock))),
        VgmStateTrackerKind::Ymf278b => Tracker::Ymf278b(Ymf278bState::new(clock)),
    }
}
