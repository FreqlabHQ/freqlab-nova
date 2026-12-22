/// How many voices an instrument has, for hosts that modulate per voice (CLAP voice-info).
pub trait PluginVoiceInfoExtension: Send + Sync + 'static {
    /// `(voice_count, voice_capacity, supports_overlapping_notes)`. `[main-thread]`
    fn voice_info(&self) -> (u32, u32, bool);
}
