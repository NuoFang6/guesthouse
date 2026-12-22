/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
#import "output_mixer.h"
#import <CoreAudio/CoreAudio.h>
#import <CoreAudio/CATapDescription.h>
#import <CoreAudio/AudioHardwareTapping.h>
#import <libproc.h>
#import <stdatomic.h>

static const AudioObjectID systemObject = kAudioObjectSystemObject;

static OSStatus readProperty(AudioObjectID object, AudioObjectPropertySelector key,
                             AudioObjectPropertyScope scope, void *value, UInt32 size) {
    AudioObjectPropertyAddress addr = {key, scope, kAudioObjectPropertyElementMain};
    return AudioObjectGetPropertyData(object, &addr, 0, NULL, &size, value);
}

static AudioObjectID outputDevice(void) {
    AudioObjectID device = 0;
    readProperty(systemObject, kAudioHardwarePropertyDefaultOutputDevice,
                 kAudioObjectPropertyScopeGlobal, &device, sizeof(device));
    return device;
}

static AudioObjectID processObject(pid_t pid) {
    AudioObjectPropertyAddress addr = {kAudioHardwarePropertyTranslatePIDToProcessObject,
                                       kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain};
    AudioObjectID object = 0;
    UInt32 size = sizeof(object);
    AudioObjectGetPropertyData(systemObject, &addr, sizeof(pid), &pid, &size, &object);
    return object;
}

static BOOL fail(NSError **error, NSString *message, OSStatus status) {
    if (error) {
        *error = [NSError errorWithDomain:@"com.ruxn.guesthouse.output" code:status
                                 userInfo:@{NSLocalizedDescriptionKey:message}];
    }
    return NO;
}

typedef struct {
    // Negative values encode mute while retaining the slider level (-(level+1)).
    atomic_int level;
    atomic_bool routed;
    atomic_bool heard;
    atomic_bool invalid;
    UInt32 tapStream;
} OutputState;

static OSStatus render(__unused AudioDeviceID device, __unused const AudioTimeStamp *now, const AudioBufferList *input,
                       __unused const AudioTimeStamp *inputTime, AudioBufferList *output,
                       __unused const AudioTimeStamp *outputTime, void *context) {
    OutputState *state = context;
    for (UInt32 i = 0; i < output->mNumberBuffers; ++i) {
        AudioBuffer *buffer = &output->mBuffers[i];
        if (buffer->mData) memset(buffer->mData, 0, buffer->mDataByteSize);
    }
    // The IOProc has precisely one tap stream enabled. All device inputs are disabled.
    if (state->tapStream >= input->mNumberBuffers || !output->mNumberBuffers) {
        atomic_store(&state->invalid, true);
        return noErr;
    }
    const AudioBuffer *source = &input->mBuffers[state->tapStream];
    AudioBuffer *dest = &output->mBuffers[0];
    if (!source->mData || !dest->mData) return noErr;
    if (source->mNumberChannels != dest->mNumberChannels) {
        atomic_store(&state->invalid, true);
        return noErr;
    }
    const Float32 *samples = source->mData;
    size_t count = MIN(source->mDataByteSize, dest->mDataByteSize) / sizeof(Float32);
    if (!atomic_load_explicit(&state->routed, memory_order_acquire)) {
        // Keep QEMU playing directly until Core Audio has actually delivered VM audio.
        // On systems denying capture a valid tap can keep returning zeros.
        if (!atomic_load_explicit(&state->heard, memory_order_relaxed)) {
            for (size_t i = 0; i < count; ++i) {
                if (samples[i] != 0) {
                    atomic_store_explicit(&state->heard, true, memory_order_release);
                    break;
                }
            }
        }
        return noErr;
    }
    int level = atomic_load_explicit(&state->level, memory_order_relaxed);
    Float32 gain = MAX(0, level) / 100.0f;
    Float32 *result = dest->mData;
    for (size_t i = 0; i < count; ++i) result[i] = samples[i] * gain;
    return noErr;
}

@implementation GHOutputMixer {
    AudioObjectID _tap, _aggregate, _output, _process;
    AudioDeviceIOProcID _io;
    CATapDescription *_desc;
    OutputState _state;
    pid_t _pid;
    uint64_t _seconds, _micros;
}

- (BOOL)processCurrent {
    struct proc_bsdinfo info = {};
    return proc_pidinfo(_pid, PROC_PIDTBSDINFO, 0, &info, sizeof(info)) == sizeof(info)
        && info.pbi_start_tvsec == _seconds && info.pbi_start_tvusec == _micros;
}

+ (instancetype)mixerForPIDFile:(NSString *)file error:(NSError **)error {
    GHOutputMixer *m = [[self alloc] init];
    NSString *identity = [NSString stringWithContentsOfFile:file encoding:NSUTF8StringEncoding error:NULL];
    unsigned long long seconds, micros;
    int pid;
    if (!identity || sscanf(identity.UTF8String, "%d %llu.%llu", &pid, &seconds, &micros) != 3 || pid <= 1) {
        fail(error, @"The VM audio process is unavailable.", -1);
        return nil;
    }
    m->_pid = pid;
    m->_seconds = seconds;
    m->_micros = micros;
    if (![m processCurrent] || !(m->_process = processObject(pid)) || ![m processCurrent]) {
        fail(error, @"Play audio in the VM to connect its sound output.", -1);
        return nil;
    }
    if (![m start:error]) { [m stop]; return nil; }
    return m;
}

- (BOOL)start:(NSError **)error {
    _output = outputDevice();
    CFStringRef uid = NULL;
    OSStatus rc = readProperty(_output, kAudioDevicePropertyDeviceUID, kAudioObjectPropertyScopeGlobal,
                               &uid, sizeof(uid));
    if (rc || !uid) return fail(error, @"The Mac output device is unavailable.", rc);
    NSString *deviceUID = CFBridgingRelease(uid);
    // Tap just this hardware stream so the format follows the actual device.
    _desc = [[CATapDescription alloc] initWithProcesses:@[@(_process)] andDeviceUID:deviceUID withStream:0];
    _desc.name = @"Guesthouse VM sound";
    _desc.privateTap = YES;
    _desc.processRestoreEnabled = NO;
    _desc.muteBehavior = CATapUnmuted;
    rc = AudioHardwareCreateProcessTap(_desc, &_tap);
    if (rc) return fail(error, @"Allow Guesthouse to capture system audio in Privacy & Security.", rc);
    NSDictionary *config = @{
        @kAudioAggregateDeviceNameKey:@"Guesthouse VM sound",
        @kAudioAggregateDeviceUIDKey:NSUUID.UUID.UUIDString,
        @kAudioAggregateDeviceIsPrivateKey:@YES,
        @kAudioAggregateDeviceMainSubDeviceKey:deviceUID,
        @kAudioAggregateDeviceSubDeviceListKey:@[@{@kAudioSubDeviceUIDKey:deviceUID}],
        @kAudioAggregateDeviceTapListKey:@[@{@kAudioSubTapUIDKey:_desc.UUID.UUIDString,
                                              @kAudioSubTapDriftCompensationKey:@YES}]
    };
    rc = AudioHardwareCreateAggregateDevice((__bridge CFDictionaryRef)config, &_aggregate);
    if (rc) return fail(error, @"Could not open the VM audio route.", rc);

    // In a HAL aggregate, subdevice streams precede tap streams. Check the real
    // stream counts and formats, then explicitly disable all physical inputs.
    AudioObjectPropertyAddress streams = {kAudioDevicePropertyStreams, kAudioDevicePropertyScopeInput, 0};
    UInt32 physicalBytes = 0, inputBytes = 0;
    if (AudioObjectGetPropertyDataSize(_output, &streams, 0, NULL, &physicalBytes) ||
        AudioObjectGetPropertyDataSize(_aggregate, &streams, 0, NULL, &inputBytes) ||
        inputBytes != physicalBytes + sizeof(AudioStreamID)) {
        return fail(error, @"Could not identify the VM audio stream on this output.", -1);
    }
    UInt32 inputs = inputBytes / sizeof(AudioStreamID);
    AudioStreamBasicDescription tapFormat = {}, outFormat = {};
    if (readProperty(_tap, kAudioTapPropertyFormat, kAudioObjectPropertyScopeGlobal, &tapFormat, sizeof(tapFormat)) ||
        readProperty(_aggregate, kAudioDevicePropertyStreamFormat, kAudioDevicePropertyScopeOutput, &outFormat, sizeof(outFormat)) ||
        tapFormat.mFormatID != kAudioFormatLinearPCM || !(tapFormat.mFormatFlags & kAudioFormatFlagIsFloat) ||
        outFormat.mFormatID != kAudioFormatLinearPCM || !(outFormat.mFormatFlags & kAudioFormatFlagIsFloat) ||
        tapFormat.mBitsPerChannel != 32 || outFormat.mBitsPerChannel != 32 ||
        tapFormat.mChannelsPerFrame != outFormat.mChannelsPerFrame ||
        ((tapFormat.mFormatFlags | outFormat.mFormatFlags) & kAudioFormatFlagIsNonInterleaved &&
         outFormat.mChannelsPerFrame > 1) || tapFormat.mSampleRate != outFormat.mSampleRate) {
        return fail(error, @"This audio output format cannot be mixed.", -1);
    }
    atomic_init(&_state.level, 100);
    atomic_init(&_state.routed, false);
    atomic_init(&_state.heard, false);
    atomic_init(&_state.invalid, false);
    _state.tapStream = inputs - 1;
    rc = AudioDeviceCreateIOProcID(_aggregate, render, &_state, &_io);
    if (rc) return fail(error, @"Could not create the VM audio mixer.", rc);
    UInt32 usageSize = (UInt32)offsetof(AudioHardwareIOProcStreamUsage, mStreamIsOn) + inputs * sizeof(UInt32);
    AudioHardwareIOProcStreamUsage *usage = calloc(1, usageSize);
    if (!usage) return fail(error, @"Could not allocate the VM audio route.", -1);
    usage->mIOProc = _io;
    usage->mNumberStreams = inputs;
    usage->mStreamIsOn[inputs - 1] = 1;
    AudioObjectPropertyAddress used = {kAudioDevicePropertyIOProcStreamUsage,kAudioDevicePropertyScopeInput,0};
    rc = AudioObjectSetPropertyData(_aggregate, &used, 0, NULL, usageSize, usage);
    free(usage);
    if (rc) return fail(error, @"Could not isolate the VM audio stream.", rc);
    rc = AudioDeviceStart(_aggregate, _io);
    return !rc || fail(error, @"Could not start VM audio. Check System Audio Recording permission.", rc);
}

- (BOOL)receivedSignal { return atomic_load_explicit(&_state.heard, memory_order_acquire); }
- (BOOL)routeCurrent {
    return _tap && !atomic_load(&_state.invalid) && _output == outputDevice() &&
        [self processCurrent] && _process == processObject(_pid);
}
- (NSInteger)level { int n = atomic_load(&_state.level); return n < 0 ? -n-1 : n; }
- (BOOL)isMuted { return atomic_load(&_state.level) < 0; }

- (BOOL)applyLevel:(NSInteger)level muted:(BOOL)muted error:(NSError **)error {
    if (!self.receivedSignal || !self.routeCurrent || level < 0 || level > 100)
        return fail(error, @"The VM audio route is unavailable.", -1);
    if (!atomic_load(&_state.routed)) {
        _desc.muteBehavior = CATapMutedWhenTapped;
        CATapDescription *desc = _desc;
        AudioObjectPropertyAddress key = {kAudioTapPropertyDescription,kAudioObjectPropertyScopeGlobal,0};
        OSStatus rc = AudioObjectSetPropertyData(_tap, &key, 0, NULL, sizeof(desc), &desc);
        CFTypeRef actual = NULL;
        if (!rc) rc = readProperty(_tap, kAudioTapPropertyDescription, kAudioObjectPropertyScopeGlobal,
                                   &actual, sizeof(actual));
        CATapDescription *applied = CFBridgingRelease(actual);
        if (rc || applied.muteBehavior != CATapMutedWhenTapped) {
            [self stop];
            return fail(error, @"Could not route VM playback through its volume control.", rc);
        }
        atomic_store(&_state.level, muted ? -(int)level-1 : (int)level);
        atomic_store_explicit(&_state.routed, true, memory_order_release);
    } else {
        atomic_store(&_state.level, muted ? -(int)level-1 : (int)level);
    }
    return YES;
}

- (void)stop {
    if (_io) {
        AudioDeviceStop(_aggregate, _io);
        AudioDeviceDestroyIOProcID(_aggregate, _io);
        _io = NULL;
    }
    if (_aggregate) { AudioHardwareDestroyAggregateDevice(_aggregate); _aggregate = 0; }
    if (_tap) { AudioHardwareDestroyProcessTap(_tap); _tap = 0; }
}
- (void)dealloc { [self stop]; }
@end

#import "media_shim.h"

void *gh_output_tap_open(const char *pidFile, char **error) {
    @autoreleasepool {
        NSError *reason = nil;
        GHOutputMixer *tap = [GHOutputMixer mixerForPIDFile:[NSString stringWithUTF8String:pidFile] error:&reason];
        if (!tap) *error = strdup((reason.localizedDescription ?: @"The VM audio process is unavailable.").UTF8String);
        return (__bridge_retained void *)tap;
    }
}

bool gh_output_tap_current(void *raw) {
    return [(__bridge GHOutputMixer *)raw routeCurrent];
}

char *gh_output_tap_update(void *raw, int requestedLevel, int requestedMute, int *level, bool *muted) {
    @autoreleasepool {
        GHOutputMixer *tap = (__bridge GHOutputMixer *)raw;
        if (!tap.receivedSignal)
            return strdup("Play sound in the VM and allow Guesthouse in System Audio Recording.");
        if (requestedLevel >= 0 || requestedMute >= 0) {
            NSInteger percent = requestedLevel < 0 ? tap.level : (requestedLevel * 100 + 127) / 255;
            NSError *error = nil;
            if (![tap applyLevel:percent muted:requestedMute < 0 ? tap.isMuted : requestedMute != 0 error:&error])
                return strdup((error.localizedDescription ?: @"The VM audio route is unavailable.").UTF8String);
        }
        *level = (int)((tap.level * 255 + 50) / 100);
        *muted = tap.isMuted;
        return NULL;
    }
}

void gh_output_tap_close(void *raw) {
    GHOutputMixer *tap = (__bridge_transfer GHOutputMixer *)raw;
    [tap stop];
}
