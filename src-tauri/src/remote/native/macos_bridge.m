#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>

#include <stdint.h>
#include <string.h>

typedef struct {
    uint32_t id;
    int32_t x;
    int32_t y;
    uint32_t width;
    uint32_t height;
    double scale;
    uint8_t primary;
    uint8_t builtin;
} FMDisplayInfo;

static void FMError(char *buffer, size_t capacity, NSString *message) {
    if (capacity == 0) return;
    const char *text = (message ?: @"Unknown screen capture error").UTF8String;
    snprintf(buffer, capacity, "%s", text ?: "Screen capture failed");
}

static BOOL FMSessionActive(void) {
    NSDictionary *session = CFBridgingRelease(CGSessionCopyCurrentDictionary());
    if (!session) return NO;
    BOOL console = [session[(__bridge NSString *)kCGSessionOnConsoleKey] boolValue];
    BOOL loggedIn = [session[(__bridge NSString *)kCGSessionLoginDoneKey] boolValue];
    // CoreGraphics' session dictionary also exposes the lock state. The public
    // login/console checks and SCK suspended/stopped events remain independent
    // guards if that supplementary key is absent on a future macOS version.
    BOOL locked = [session[@"CGSSessionScreenIsLocked"] boolValue];
    return console && loggedIn && !locked;
}

uint32_t fm_remote_permissions(void) {
    @autoreleasepool {
        uint32_t flags = 0;
        if (@available(macOS 13.0, *)) flags |= 1;
        if (CGPreflightScreenCaptureAccess()) flags |= 2;
        if (AXIsProcessTrusted()) flags |= 4;
        if (FMSessionActive()) flags |= 8;
        return flags;
    }
}

void fm_remote_request_permissions(void) {
    // Prompting is only invoked by the local settings action, never by a peer.
    dispatch_async(dispatch_get_main_queue(), ^{
        @autoreleasepool {
            if (!CGPreflightScreenCaptureAccess()) CGRequestScreenCaptureAccess();
            NSDictionary *options = @{(__bridge NSString *)kAXTrustedCheckOptionPrompt: @YES};
            AXIsProcessTrustedWithOptions((__bridge CFDictionaryRef)options);
        }
    });
}

int32_t fm_remote_displays(FMDisplayInfo *output, size_t capacity) {
    @autoreleasepool {
        CGDirectDisplayID ids[64];
        uint32_t count = 0;
        if (CGGetActiveDisplayList(64, ids, &count) != kCGErrorSuccess || count > capacity) return -1;
        for (uint32_t i = 0; i < count; i++) {
            CGRect bounds = CGDisplayBounds(ids[i]);
            CGDisplayModeRef mode = CGDisplayCopyDisplayMode(ids[i]);
            double scale = mode && bounds.size.width > 0
                ? (double)CGDisplayModeGetPixelWidth(mode) / bounds.size.width : 1.0;
            if (mode) CGDisplayModeRelease(mode);
            output[i] = (FMDisplayInfo) {
                .id = ids[i], .x = (int32_t)bounds.origin.x, .y = (int32_t)bounds.origin.y,
                .width = (uint32_t)bounds.size.width, .height = (uint32_t)bounds.size.height,
                .scale = scale, .primary = CGDisplayIsMain(ids[i]) != 0,
                .builtin = CGDisplayIsBuiltin(ids[i]) != 0
            };
        }
        return (int32_t)count;
    }
}

API_AVAILABLE(macos(13.0))
@interface FMRemoteCapture : NSObject <SCStreamOutput, SCStreamDelegate>
@property(nonatomic, strong) SCStream *stream;
@property(nonatomic, strong) NSCondition *condition;
@property(nonatomic, strong) NSData *latestFrame;
@property(nonatomic, copy) NSString *failure;
@property(nonatomic) uint32_t width;
@property(nonatomic) uint32_t height;
@property(nonatomic) uint32_t displayID;
@property(nonatomic) CGRect bounds;
@property(nonatomic) size_t sourceWidth;
@property(nonatomic) size_t sourceHeight;
@property(nonatomic) NSTimeInterval lastUsed;
@property(nonatomic) BOOL stopped;
@end

@implementation FMRemoteCapture
- (instancetype)init {
    if ((self = [super init])) _condition = [[NSCondition alloc] init];
    return self;
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    [self.condition lock];
    if (!self.stopped) {
        self.latestFrame = nil;
        self.failure = error.localizedDescription ?: @"Screen capture stopped";
        [self.condition broadcast];
    }
    [self.condition unlock];
}

- (void)stream:(SCStream *)stream didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
        ofType:(SCStreamOutputType)type {
    @autoreleasepool {
        if (type != SCStreamOutputTypeScreen || !CMSampleBufferIsValid(sampleBuffer)) return;
        NSArray *attachments = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, false);
        NSNumber *status = attachments.firstObject[SCStreamFrameInfoStatus];
        if (!status) return;
        if (status.integerValue == SCFrameStatusIdle) return;
        if (status.integerValue == SCFrameStatusStarted) return;
        if (status.integerValue != SCFrameStatusComplete) {
            [self.condition lock];
            if (!self.stopped) {
                self.latestFrame = nil;
                self.failure = @"桌面捕获已暂停；请确认电脑未锁屏且屏幕录制权限仍然有效";
                [self.condition broadcast];
            }
            [self.condition unlock];
            return;
        }
        CVPixelBufferRef image = CMSampleBufferGetImageBuffer(sampleBuffer);
        if (!image || CVPixelBufferGetPixelFormatType(image) != kCVPixelFormatType_32BGRA) return;
        size_t width = CVPixelBufferGetWidth(image), height = CVPixelBufferGetHeight(image);
        if (!width || !height || width > 1920 || height > 1080) return;
        if (CVPixelBufferLockBaseAddress(image, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) return;
        const uint8_t *source = CVPixelBufferGetBaseAddress(image);
        size_t stride = CVPixelBufferGetBytesPerRow(image);
        if (!source || stride < width * 4) {
            CVPixelBufferUnlockBaseAddress(image, kCVPixelBufferLock_ReadOnly);
            return;
        }
        NSMutableData *frame = [NSMutableData dataWithLength:width * height * 4];
        for (size_t row = 0; row < height; row++) {
            memcpy((uint8_t *)frame.mutableBytes + row * width * 4, source + row * stride, width * 4);
        }
        CVPixelBufferUnlockBaseAddress(image, kCVPixelBufferLock_ReadOnly);
        [self.condition lock];
        if (!self.stopped) {
            self.latestFrame = frame;
            self.width = (uint32_t)width;
            self.height = (uint32_t)height;
            [self.condition broadcast];
        }
        [self.condition unlock];
    }
}
@end

// Only the Rust native worker accesses this bounded cache and its stream handles.
// SCK callbacks protect per-stream image/error state with NSCondition. The cache
// itself uses only Foundation types; no SCK class is used on macOS 12.
static NSMutableDictionary<NSNumber *, id> *FMLiveCaptures = nil;
static const NSUInteger FMMaxCaptureStreams = 4;
static const NSTimeInterval FMCaptureIdleSeconds = 2.0;

API_AVAILABLE(macos(13.0))
static void FMStopCapture(FMRemoteCapture *capture) {
    if (!capture) return;
    [capture.condition lock];
    capture.stopped = YES;
    capture.latestFrame = nil;
    capture.failure = @"屏幕捕获已结束";
    [capture.condition broadcast];
    [capture.condition unlock];
    SCStream *stream = capture.stream;
    capture.stream = nil;
    [stream removeStreamOutput:capture type:SCStreamOutputTypeScreen error:NULL];
    [stream stopCaptureWithCompletionHandler:^(NSError *error) { (void)error; }];
}

API_AVAILABLE(macos(13.0))
static void FMRemoveCapture(NSNumber *key) {
    FMRemoteCapture *capture = FMLiveCaptures[key];
    [FMLiveCaptures removeObjectForKey:key];
    FMStopCapture(capture);
}

void fm_remote_stop_capture(void) {
    @autoreleasepool {
        if (@available(macOS 13.0, *)) {
            for (NSNumber *key in FMLiveCaptures.allKeys) FMRemoveCapture(key);
            FMLiveCaptures = nil;
        }
    }
}

typedef struct {
    CGRect bounds;
    size_t sourceWidth;
    size_t sourceHeight;
} FMCaptureGeometry;

static FMCaptureGeometry FMGeometry(CGDirectDisplayID displayID) {
    CGRect bounds = CGDisplayBounds(displayID);
    CGDisplayModeRef mode = CGDisplayCopyDisplayMode(displayID);
    double scale = mode && CGDisplayModeGetWidth(mode) > 0
        ? (double)CGDisplayModeGetPixelWidth(mode) / CGDisplayModeGetWidth(mode) : 1.0;
    if (mode) CGDisplayModeRelease(mode);
    // Bounds preserve the rotated aspect ratio even when the physical mode does not.
    return (FMCaptureGeometry) {
        .bounds = bounds,
        .sourceWidth = (size_t)(bounds.size.width * scale),
        .sourceHeight = (size_t)(bounds.size.height * scale)
    };
}

API_AVAILABLE(macos(13.0))
static FMRemoteCapture *FMStartCapture(CGDirectDisplayID displayID,
                                      FMCaptureGeometry geometry, NSString **failure) {
    dispatch_semaphore_t contentReady = dispatch_semaphore_create(0);
    __block SCShareableContent *content = nil;
    __block NSError *contentError = nil;
    [SCShareableContent getShareableContentExcludingDesktopWindows:NO onScreenWindowsOnly:YES
        completionHandler:^(SCShareableContent *value, NSError *error) {
            content = value;
            contentError = error;
            dispatch_semaphore_signal(contentReady);
        }];
    if (dispatch_semaphore_wait(contentReady, dispatch_time(DISPATCH_TIME_NOW, 4 * NSEC_PER_SEC))) {
        *failure = @"读取屏幕内容超时，请检查屏幕录制权限";
        return nil;
    }
    if (!content) {
        *failure = contentError.localizedDescription ?: @"无法读取屏幕内容";
        return nil;
    }
    SCDisplay *selected = nil;
    for (SCDisplay *display in content.displays) {
        if (display.displayID == displayID) { selected = display; break; }
    }
    if (!selected) { *failure = @"显示器已断开"; return nil; }
    SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:selected excludingWindows:@[]];
    SCStreamConfiguration *configuration = [[SCStreamConfiguration alloc] init];
    size_t sourceWidth = geometry.sourceWidth, sourceHeight = geometry.sourceHeight;
    if (!sourceWidth || !sourceHeight) { *failure = @"显示器尺寸无效"; return nil; }
    double ratio = MIN(1.0, MIN(1920.0 / sourceWidth, 1080.0 / sourceHeight));
    configuration.width = MAX(1, (size_t)(sourceWidth * ratio));
    configuration.height = MAX(1, (size_t)(sourceHeight * ratio));
    configuration.pixelFormat = kCVPixelFormatType_32BGRA;
    configuration.minimumFrameInterval = CMTimeMake(1, 15);
    configuration.queueDepth = 3;
    configuration.showsCursor = YES;
    configuration.capturesAudio = NO;
    FMRemoteCapture *capture = [[FMRemoteCapture alloc] init];
    capture.displayID = displayID;
    capture.bounds = geometry.bounds;
    capture.sourceWidth = sourceWidth;
    capture.sourceHeight = sourceHeight;
    capture.stream = [[SCStream alloc] initWithFilter:filter configuration:configuration delegate:capture];
    NSError *outputError = nil;
    dispatch_queue_t queue = dispatch_queue_create("com.filemaster.remote.capture", DISPATCH_QUEUE_SERIAL);
    if (![capture.stream addStreamOutput:capture type:SCStreamOutputTypeScreen sampleHandlerQueue:queue error:&outputError]) {
        *failure = outputError.localizedDescription ?: @"无法启动屏幕捕获输出";
        FMStopCapture(capture);
        return nil;
    }
    dispatch_semaphore_t started = dispatch_semaphore_create(0);
    __block NSError *startError = nil;
    SCStream *stream = capture.stream;
    [stream startCaptureWithCompletionHandler:^(NSError *error) {
        startError = error;
        dispatch_semaphore_signal(started);
        // A startup timeout can race with SCK's completion. Stop again if the
        // worker has already abandoned this stream so a late start cannot leak.
        [capture.condition lock];
        BOOL stopped = capture.stopped;
        [capture.condition unlock];
        if (stopped) [stream stopCaptureWithCompletionHandler:^(NSError *stopError) { (void)stopError; }];
    }];
    BOOL timedOut = dispatch_semaphore_wait(started, dispatch_time(DISPATCH_TIME_NOW, 4 * NSEC_PER_SEC)) != 0;
    if (timedOut || startError) {
        *failure = timedOut ? @"启动屏幕捕获超时" : startError.localizedDescription;
        FMStopCapture(capture);
        return nil;
    }
    return capture;
}

int32_t fm_remote_capture(uint32_t displayID, uint8_t *buffer, size_t capacity,
                         uint32_t *width, uint32_t *height, char *error, size_t errorCapacity) {
    @autoreleasepool {
        if (@available(macOS 13.0, *)) {
            if ((fm_remote_permissions() & 15) != 15) {
                FMError(error, errorCapacity, @"屏幕录制/辅助功能权限缺失，或桌面已锁定");
                fm_remote_stop_capture();
                return -1;
            }
            if (!FMLiveCaptures) FMLiveCaptures = [NSMutableDictionary dictionary];
            NSTimeInterval now = NSProcessInfo.processInfo.systemUptime;
            for (NSNumber *key in FMLiveCaptures.allKeys) {
                FMRemoteCapture *cached = FMLiveCaptures[key];
                if (!CGDisplayIsActive(cached.displayID) || now - cached.lastUsed > FMCaptureIdleSeconds) {
                    FMRemoveCapture(key);
                }
            }
            NSNumber *key = @(displayID);
            FMCaptureGeometry geometry = FMGeometry(displayID);
            FMRemoteCapture *capture = FMLiveCaptures[key];
            if (capture && (!CGRectEqualToRect(capture.bounds, geometry.bounds)
                    || capture.sourceWidth != geometry.sourceWidth
                    || capture.sourceHeight != geometry.sourceHeight)) {
                FMRemoveCapture(key);
                capture = nil;
            }
            if (!capture) {
                if (FMLiveCaptures.count >= FMMaxCaptureStreams) {
                    NSNumber *oldest = nil;
                    NSTimeInterval oldestUse = now;
                    for (NSNumber *candidate in FMLiveCaptures) {
                        FMRemoteCapture *cached = FMLiveCaptures[candidate];
                        if (!oldest || cached.lastUsed < oldestUse) {
                            oldest = candidate;
                            oldestUse = cached.lastUsed;
                        }
                    }
                    FMRemoveCapture(oldest);
                }
                NSString *failure = nil;
                capture = FMStartCapture(displayID, geometry, &failure);
                if (!capture) { FMError(error, errorCapacity, failure); return -1; }
                FMLiveCaptures[key] = capture;
            }
            capture.lastUsed = NSProcessInfo.processInfo.systemUptime;
            [capture.condition lock];
            NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:3.0];
            while (!capture.latestFrame && !capture.failure) {
                if (![capture.condition waitUntilDate:deadline]) break;
            }
            if (capture.failure || !capture.latestFrame) {
                FMError(error, errorCapacity, capture.failure ?: @"等待屏幕首帧超时");
                [capture.condition unlock];
                FMRemoveCapture(key);
                return -1;
            }
            if (capture.latestFrame.length > capacity) {
                FMError(error, errorCapacity, @"屏幕帧超出缓冲区限制");
                [capture.condition unlock];
                FMRemoveCapture(key);
                return -1;
            }
            memcpy(buffer, capture.latestFrame.bytes, capture.latestFrame.length);
            *width = capture.width;
            *height = capture.height;
            [capture.condition unlock];
            return 0;
        }
        FMError(error, errorCapacity, @"允许控制本机需要 macOS 13 或更新版本");
        return -1;
    }
}
