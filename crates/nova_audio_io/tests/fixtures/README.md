Test fixtures, generated with ffmpeg (no third-party audio): 0.25 s at 44.1 kHz, stereo,
a 440 Hz sine on the left and 660 Hz on the right, peak 0.0625 (the sine source is 1/8
scale, halved).

    ffmpeg -f lavfi -i "sine=frequency=440:sample_rate=44100:duration=0.25" \
           -f lavfi -i "sine=frequency=660:sample_rate=44100:duration=0.25" \
           -filter_complex "[0:a][1:a]amerge=inputs=2,volume=0.5[a]" -map "[a]" tone.wav
    ffmpeg -i tone.wav tone.flac
    ffmpeg -i tone.wav tone.aiff
    ffmpeg -i tone.wav -c:a libmp3lame -b:a 96k tone.mp3
    ffmpeg -i tone.wav -c:a vorbis -strict -2 -ac 2 tone.ogg
    ffmpeg -i tone.wav -c:a aac -b:a 96k tone-ffmpeg.m4a

FFmpeg's MP3 records the encoder delay and padding in a LAME tag, its M4A in an edit list
(`elst`, 1024 priming frames); afconvert's M4A in an `iTunSMPB` tag (2112). tests/gapless.rs
checks each decodes to tone.wav's 11,025 frames, lined up with it.

CAF, Apple Lossless and AAC, made from tone.wav with macOS afconvert (Core Audio's own
encoders), and an RF64 file with Broadcast WAV and INFO metadata from ffmpeg:

    afconvert -f caff -d LEI16 tone.wav tone.caf
    afconvert -f caff -d alac tone.wav tone-alac.caf
    afconvert -f m4af -d alac tone.wav tone-alac.m4a
    afconvert -f m4af -d aac -b 96000 tone.wav tone.m4a
    ffmpeg -i tone.wav -rf64 always -write_bext 1 -metadata description="ffmpeg bext" \
           -metadata originator="ffmpeg" -metadata origination_date="2026-11-17" \
           -metadata origination_time="12:34:56" -metadata time_reference=88200 \
           -metadata coding_history="A=PCM,F=44100" \
           -metadata umid=0x060A2B340101010501010D43130000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000 \
           -metadata title="Tone" -metadata artist="Nova" tone-rf64.wav

`markers-core-audio.caf`: 2000 frames of 16-bit mono written by Core Audio's
`AudioFile` API (`AudioFileCreateWithURL` with `kAudioFileCAFType`, then
`kAudioFilePropertyMarkerList`: a generic marker "Hit" at 10, sustain-loop markers at 100
and 900; and `kAudioFilePropertyRegionList`: region 4 "Verse", 400..650), from a small
Swift program run once on macOS 26 (not kept in the repo). Core Audio names markers by
marker id and regions by region id, from one `strg` id space; Nova writes them the same
way, and the same program read Nova's `markers.caf` (from
`caf_markers_regions_loops_and_instrument_round_trip`) back with every marker, loop and
the region's name.
