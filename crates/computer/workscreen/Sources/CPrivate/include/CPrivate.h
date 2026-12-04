// Private macOS interfaces the prototype needs. None of them is public API; each is used by shipping
// third-party apps (DeskPad/BetterDisplay for CGVirtualDisplay, AltTab for remote-token AX and HW capture).
#import <Foundation/Foundation.h>
#import <CoreGraphics/CoreGraphics.h>
#import <ApplicationServices/ApplicationServices.h>

@class CGVirtualDisplay;
@interface CGVirtualDisplayDescriptor : NSObject
@property (retain, nonatomic) dispatch_queue_t queue;
@property (retain, nonatomic) NSString *name;
@property (nonatomic) unsigned int maxPixelsHigh;
@property (nonatomic) unsigned int maxPixelsWide;
@property (nonatomic) CGSize sizeInMillimeters;
@property (nonatomic) unsigned int serialNum;
@property (nonatomic) unsigned int productID;
@property (nonatomic) unsigned int vendorID;
@property (copy, nonatomic) void (^terminationHandler)(id, CGVirtualDisplay *);
@end
@interface CGVirtualDisplayMode : NSObject
- (instancetype)initWithWidth:(unsigned int)width height:(unsigned int)height refreshRate:(double)refreshRate;
@end
@interface CGVirtualDisplaySettings : NSObject
@property (retain, nonatomic) NSArray<CGVirtualDisplayMode *> *modes;
@property (nonatomic) unsigned int hiDPI;
@end
@interface CGVirtualDisplay : NSObject
- (instancetype)initWithDescriptor:(CGVirtualDisplayDescriptor *)descriptor;
- (BOOL)applySettings:(CGVirtualDisplaySettings *)settings;
@property (readonly, nonatomic) unsigned int displayID;
@end

int32_t SLSMainConnectionID(void);
CFArrayRef SLSHWCaptureWindowList(int32_t cid, uint32_t *list, uint32_t count, uint32_t options) CF_RETURNS_RETAINED;
CFArrayRef SLSCopySpacesForWindows(int32_t cid, int32_t mask, CFArrayRef windows) CF_RETURNS_RETAINED;
CFArrayRef SLSCopyManagedDisplaySpaces(int32_t cid) CF_RETURNS_RETAINED;
uint64_t SLSGetActiveSpace(int32_t cid);
void SLEventPostToPid(pid_t pid, CGEventRef event);
CGError SLPSPostEventRecordTo(ProcessSerialNumber *psn, uint8_t *bytes);
int vsc_psn_for_pid(pid_t pid, ProcessSerialNumber *psn);
/// The front process as the window server holds it, live (SkyLight's _SLPSGetFrontProcess); 0 when unknown.
pid_t vsc_front_pid(void);
AXUIElementRef _AXUIElementCreateWithRemoteToken(CFDataRef token) CF_RETURNS_RETAINED;
void SLSMoveWindowsToManagedSpace(int32_t cid, CFArrayRef windows, uint64_t space);
AXError _AXUIElementGetWindow(AXUIElementRef element, uint32_t *windowID);
