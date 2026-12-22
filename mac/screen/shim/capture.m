/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
#import "media_shim.h"
#import "../../host/include/guesthouse_core.h"
#import <AVFoundation/AVFoundation.h>
#import <VideoToolbox/VideoToolbox.h>
#import <QuartzCore/QuartzCore.h>

static NSString *consumeCoreError(char *error) {
    if (!error) return nil;
    NSString *message = [NSString stringWithUTF8String:error];
    guesthouse_string_free(error);
    return message;
}

// A delegate queue for each device also orders its permission reply, USB
// attach/detach and samples. No frames are retained across delegate calls.
@interface GHPeripheralCapture : NSObject <AVCaptureAudioDataOutputSampleBufferDelegate,
                                            AVCaptureVideoDataOutputSampleBufferDelegate>
- (instancetype)initWithID:(NSString *)identifier camera:(BOOL)camera;
- (void)toggle;
- (BOOL)readEnabled:(bool *)enabled busy:(bool *)busy notice:(char **)notice;
- (void)shutdown;
@end

@implementation GHPeripheralCapture {
    NSString *_identifier;
    BOOL _camera, _busy, _enabled, _closed, _dirty;
    NSString *_notice;
    dispatch_queue_t _queue;
    AVCaptureSession *_session;
    AVCaptureDeviceRotationCoordinator *_rotation;
    AVCaptureConnection *_videoConnection;
    id _runtimeObserver, _disconnectObserver;
    GuesthouseCamera *_cameraLink;
    GuesthouseMicrophone *_micLink;
    VTPixelTransferSessionRef _transfer;
    CVPixelBufferRef _destination;
    NSMutableData *_storage;
    CFTimeInterval _nextFrame;
}

- (instancetype)initWithID:(NSString *)identifier camera:(BOOL)camera {
    self = [super init];
    if (self) {
        _identifier = [identifier copy];
        _camera = camera;
        _dirty = YES;
        _queue = dispatch_queue_create(camera ? "com.ruxn.guesthouse.screen.camera" :
                                                "com.ruxn.guesthouse.screen.microphone", DISPATCH_QUEUE_SERIAL);
    }
    return self;
}

// The Rust viewer can read state without waiting for camera configuration or QMP.
- (BOOL)readEnabled:(bool *)enabled busy:(bool *)busy notice:(char **)notice {
    @synchronized (self) {
        if (!_dirty) return NO;
        _dirty = NO;
        *enabled = _enabled;
        *busy = _busy;
        *notice = _notice ? strdup(_notice.UTF8String) : NULL;
        return YES;
    }
}

- (void)setEnabled:(BOOL)enabled notice:(NSString *)notice {
    @synchronized (self) {
        _enabled = enabled;
        _busy = NO;
        _notice = [notice copy];
        _dirty = YES;
    }
}

- (BOOL)isClosed {
    @synchronized (self) { return _closed; }
}

- (void)toggle {
    BOOL stop;
    @synchronized (self) {
        if (_busy || _closed) return;
        _busy = YES;
        _dirty = YES;
        _notice = nil;
        stop = _enabled;
    }
    if (stop) {
        dispatch_async(_queue, ^{ [self finish:nil]; });
        return;
    }
    AVMediaType type = _camera ? AVMediaTypeVideo : AVMediaTypeAudio;
    [AVCaptureDevice requestAccessForMediaType:type completionHandler:^(BOOL granted) {
        dispatch_async(self->_queue, ^{
            if (self.isClosed) return;
            if (!granted) {
                NSString *message = self->_camera ?
                    @"Allow Guesthouse camera access in System Settings → Privacy & Security → Camera." :
                    @"Allow Guesthouse microphone access in System Settings → Privacy & Security → Microphone.";
                [self setEnabled:NO notice:message];
                return;
            }
            NSString *reason = [self start:type];
            if (reason) [self finish:reason];
            else [self setEnabled:YES notice:nil];
        });
    }];
}

- (NSString *)prepareVideo {
    if (VTPixelTransferSessionCreate(NULL, &_transfer) != noErr ||
        VTSessionSetProperty(_transfer, kVTPixelTransferPropertyKey_ScalingMode, kVTScalingMode_Letterbox) != noErr ||
        VTSessionSetProperty(_transfer, kVTPixelTransferPropertyKey_DestinationYCbCrMatrix,
                             kCVImageBufferYCbCrMatrix_ITU_R_601_4) != noErr ||
        CVPixelBufferCreate(NULL, 640, 480, kCVPixelFormatType_422YpCbCr8_yuvs,
                            (__bridge CFDictionaryRef)@{(__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey:@{}},
                            &_destination) != kCVReturnSuccess) {
        return @"The Mac could not prepare the VM camera format.";
    }
    _storage = [NSMutableData dataWithLength:640 * 480 * 2];
    return nil;
}

- (NSString *)start:(AVMediaType)type {
    AVCaptureDevice *device = [AVCaptureDevice defaultDeviceWithMediaType:type];
    if (!device) return _camera ? @"No Mac camera is available." : @"No Mac microphone is available.";
    NSError *error = nil;
    AVCaptureDeviceInput *input = [AVCaptureDeviceInput deviceInputWithDevice:device error:&error];
    if (!input) return error.localizedDescription ?: @"The Mac capture device could not be opened.";
    _session = [[AVCaptureSession alloc] init];
    [_session beginConfiguration];
    if (_camera && [_session canSetSessionPreset:AVCaptureSessionPreset640x480])
        _session.sessionPreset = AVCaptureSessionPreset640x480;
    AVCaptureOutput *output;
    if (_camera) {
        AVCaptureVideoDataOutput *video = [[AVCaptureVideoDataOutput alloc] init];
        video.alwaysDiscardsLateVideoFrames = YES;
        [video setSampleBufferDelegate:self queue:_queue];
        output = video;
    } else {
        AVCaptureAudioDataOutput *audio = [[AVCaptureAudioDataOutput alloc] init];
        audio.audioSettings = @{AVFormatIDKey:@(kAudioFormatLinearPCM), AVSampleRateKey:@48000,
                                AVNumberOfChannelsKey:@1, AVLinearPCMBitDepthKey:@16,
                                AVLinearPCMIsFloatKey:@NO, AVLinearPCMIsBigEndianKey:@NO,
                                AVLinearPCMIsNonInterleaved:@NO};
        [audio setSampleBufferDelegate:self queue:_queue];
        output = audio;
    }
    if (![_session canAddInput:input]) {
        [_session commitConfiguration];
        return @"The Mac could not use this capture input.";
    }
    [_session addInput:input];
    if (![_session canAddOutput:output]) {
        [_session commitConfiguration];
        return @"The Mac could not configure capture output.";
    }
    [_session addOutput:output];
    if (_camera) {
        _videoConnection = [output connectionWithMediaType:AVMediaTypeVideo];
        if (_videoConnection.isVideoMirroringSupported) {
            _videoConnection.automaticallyAdjustsVideoMirroring = NO;
            _videoConnection.videoMirrored = NO;
        }
        _rotation = [[AVCaptureDeviceRotationCoordinator alloc] initWithDevice:device previewLayer:nil];
        [self updateRotation];
        [_rotation addObserver:self forKeyPath:@"videoRotationAngleForHorizonLevelCapture"
                       options:0 context:NULL];
    }
    [_session commitConfiguration];
    if (_camera) {
        NSString *failure = [self prepareVideo];
        if (failure) return failure;
    } else {
        _storage = [NSMutableData data];
    }
    if (self.isClosed) return @"Capture was cancelled.";
    char *openError = NULL;
    if (_camera) _cameraLink = guesthouse_camera_open(_identifier.UTF8String, &openError);
    else _micLink = guesthouse_mic_open(_identifier.UTF8String, &openError);
    if (!_cameraLink && !_micLink) return consumeCoreError(openError) ?: @"Could not connect the VM capture device.";
    if (self.isClosed) return @"Capture was cancelled.";

    __weak GHPeripheralCapture *weakSelf = self;
    AVCaptureSession *session = _session;
    NSNotificationCenter *center = NSNotificationCenter.defaultCenter;
    _runtimeObserver = [center addObserverForName:AVCaptureSessionRuntimeErrorNotification object:session
            queue:nil usingBlock:^(NSNotification *note) {
        NSError *cause = note.userInfo[AVCaptureSessionErrorKey];
        [weakSelf failSession:session reason:cause.localizedDescription ?: @"Capture stopped."];
    }];
    _disconnectObserver = [center addObserverForName:AVCaptureDeviceWasDisconnectedNotification object:device
            queue:nil usingBlock:^(__unused NSNotification *note) {
        [weakSelf failSession:session reason:@"The Mac capture device was disconnected."];
    }];
    [_session startRunning];
    return _session.isRunning ? nil : @"The Mac capture device did not start.";
}

- (void)failSession:(AVCaptureSession *)session reason:(NSString *)reason {
    dispatch_async(_queue, ^{ if (self->_session == session) [self finish:reason]; });
}

- (void)updateRotation {
    CGFloat degrees = _rotation.videoRotationAngleForHorizonLevelCapture;
    if ([_videoConnection isVideoRotationAngleSupported:degrees]) _videoConnection.videoRotationAngle = degrees;
}

- (void)observeValueForKeyPath:(NSString *)keyPath ofObject:(id)object
                         change:(__unused NSDictionary *)change context:(void *)context {
    if ([keyPath isEqualToString:@"videoRotationAngleForHorizonLevelCapture"]) {
        dispatch_async(_queue, ^{ if (self->_rotation == object) [self updateRotation]; });
    } else {
        [super observeValueForKeyPath:keyPath ofObject:object change:change context:context];
    }
}

- (NSString *)sendPicture:(CMSampleBufferRef)sample {
    // Drop excess frames without accumulating drift when the camera delivers
    // 30/60 Hz and the guest consumes 10 Hz. Only the current picture is sent.
    CFTimeInterval now = CACurrentMediaTime();
    if (now < _nextFrame) return nil;
    _nextFrame = _nextFrame > now - 0.1 ? _nextFrame + 0.1 : now + 0.1;
    CVPixelBufferRef image = CMSampleBufferGetImageBuffer(sample);
    if (!image || VTPixelTransferSessionTransferImage(_transfer, image, _destination) != noErr ||
        CVPixelBufferLockBaseAddress(_destination, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess)
        return @"The Mac could not convert the camera picture.";
    const size_t row = 640 * 2, count = row * 480;
    size_t stride = CVPixelBufferGetBytesPerRow(_destination);
    const uint8_t *base = CVPixelBufferGetBaseAddress(_destination);
    bool sent = false;
    if (base && stride >= row) {
        if (stride != row) {
            uint8_t *packed = _storage.mutableBytes;
            for (size_t y = 0; y < 480; ++y) memcpy(packed + y * row, base + y * stride, row);
            base = packed;
        }
        sent = guesthouse_camera_write(_cameraLink, base, count);
    }
    CVPixelBufferUnlockBaseAddress(_destination, kCVPixelBufferLock_ReadOnly);
    return sent ? nil : @"The VM stopped receiving the camera picture.";
}

- (NSString *)sendAudio:(CMSampleBufferRef)sample {
    CMAudioFormatDescriptionRef description = CMSampleBufferGetFormatDescription(sample);
    const AudioStreamBasicDescription *format = description ? CMAudioFormatDescriptionGetStreamBasicDescription(description) : NULL;
    CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sample);
    if (!block || !format || format->mFormatID != kAudioFormatLinearPCM || format->mSampleRate != 48000 ||
        format->mChannelsPerFrame != 1 || format->mBytesPerFrame != 2 || format->mBitsPerChannel != 16 ||
        !(format->mFormatFlags & kAudioFormatFlagIsSignedInteger) ||
        (format->mFormatFlags & (kAudioFormatFlagIsBigEndian | kAudioFormatFlagIsFloat)))
        return @"The Mac did not deliver the requested microphone format.";
    size_t count = CMBlockBufferGetDataLength(block);
    if (!count) return nil;
    if (count > 192000 || count % 2) return @"The Mac delivered an invalid microphone buffer.";
    _storage.length = count;
    if (CMBlockBufferCopyDataBytes(block, 0, count, _storage.mutableBytes) != kCMBlockBufferNoErr ||
        !guesthouse_mic_write(_micLink, _storage.bytes, count)) return @"The VM stopped receiving microphone audio.";
    return nil;
}

- (void)captureOutput:(AVCaptureOutput *)output didOutputSampleBuffer:(CMSampleBufferRef)sample
       fromConnection:(__unused AVCaptureConnection *)connection {
    if (self.isClosed || ![_session.outputs containsObject:output]) return;
    NSString *failure = _camera ? [self sendPicture:sample] : [self sendAudio:sample];
    // Tear down outside the AVFoundation delegate invocation.
    if (failure) [self failSession:_session reason:failure];
}

- (void)finish:(NSString *)reason {
    NSNotificationCenter *center = NSNotificationCenter.defaultCenter;
    if (_runtimeObserver) [center removeObserver:_runtimeObserver];
    if (_disconnectObserver) [center removeObserver:_disconnectObserver];
    _runtimeObserver = _disconnectObserver = nil;
    if (_rotation) [_rotation removeObserver:self forKeyPath:@"videoRotationAngleForHorizonLevelCapture"];
    _rotation = nil;
    _videoConnection = nil;
    for (AVCaptureOutput *output in _session.outputs) {
        if ([output isKindOfClass:AVCaptureVideoDataOutput.class])
            [(AVCaptureVideoDataOutput *)output setSampleBufferDelegate:nil queue:NULL];
        else if ([output isKindOfClass:AVCaptureAudioDataOutput.class])
            [(AVCaptureAudioDataOutput *)output setSampleBufferDelegate:nil queue:NULL];
    }
    if (_session.isRunning) [_session stopRunning];
    _session = nil;
    if (_destination) CVPixelBufferRelease(_destination);
    _destination = NULL;
    if (_transfer) { VTPixelTransferSessionInvalidate(_transfer); CFRelease(_transfer); }
    _transfer = NULL;
    _storage = nil;
    _nextFrame = 0;
    char *error = _cameraLink ? guesthouse_camera_close(_cameraLink) : _micLink ? guesthouse_mic_close(_micLink) : NULL;
    _cameraLink = NULL;
    _micLink = NULL;
    NSString *closeError = consumeCoreError(error);
    [self setEnabled:NO notice:reason ?: closeError];
}

- (void)shutdown {
    @synchronized (self) { _closed = YES; }
    dispatch_sync(_queue, ^{ [self finish:nil]; });
}
@end

void *gh_capture_create(const char *machineID, bool camera) {
    @autoreleasepool {
        GHPeripheralCapture *capture = [[GHPeripheralCapture alloc] initWithID:[NSString stringWithUTF8String:machineID]
                                                                          camera:camera];
        return (__bridge_retained void *)capture;
    }
}
void gh_capture_toggle(void *capture) { [(__bridge GHPeripheralCapture *)capture toggle]; }
bool gh_capture_state(void *capture, bool *enabled, bool *busy, char **notice) {
    return [(__bridge GHPeripheralCapture *)capture readEnabled:enabled busy:busy notice:notice];
}
void gh_capture_destroy(void *capture) {
    GHPeripheralCapture *device = (__bridge_transfer GHPeripheralCapture *)capture;
    [device shutdown];
}
