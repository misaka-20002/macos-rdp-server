// Asks macOS to install the virtual security key driver that is inside the app (OSSystemExtensionRequest).
#import <Foundation/Foundation.h>
#import <SystemExtensions/SystemExtensions.h>

typedef void (*MacrdpDriverStatus)(int status, const char *detail);

// In the order of `driver::Status` in driver.rs.
enum { StatusReady, StatusNeedsApproval, StatusNeedsRestart, StatusFailed };

@interface MacrdpDriverRequest : NSObject <OSSystemExtensionRequestDelegate>
@property(nonatomic) MacrdpDriverStatus report;
@end

@implementation MacrdpDriverRequest
- (OSSystemExtensionReplacementAction)request:(OSSystemExtensionRequest *)request
                  actionForReplacingExtension:(OSSystemExtensionProperties *)existing
                                withExtension:(OSSystemExtensionProperties *)ext {
    return OSSystemExtensionReplacementActionReplace;
}
- (void)requestNeedsUserApproval:(OSSystemExtensionRequest *)request {
    self.report(StatusNeedsApproval, "");
}
- (void)request:(OSSystemExtensionRequest *)request didFinishWithResult:(OSSystemExtensionRequestResult)result {
    self.report(result == OSSystemExtensionRequestCompleted ? StatusReady : StatusNeedsRestart, "");
}
- (void)request:(OSSystemExtensionRequest *)request didFailWithError:(NSError *)error {
    NSString *detail = [NSString stringWithFormat:@"%@ %ld: %@", error.domain, (long)error.code,
                                                  error.localizedDescription];
    self.report(StatusFailed, detail.UTF8String);
}
@end

/// False when this program isn't an app with the driver inside. Otherwise `report` is called, from another thread.
bool macrdp_install_security_key_driver(MacrdpDriverStatus report) {
    @autoreleasepool {
        NSBundle *app = NSBundle.mainBundle;
        if (app.bundleIdentifier == nil) {
            return false;
        }
        NSString *driver = [app.bundleIdentifier stringByAppendingString:@".security-key"];
        NSString *path = [NSString stringWithFormat:@"%@/Contents/Library/SystemExtensions/%@.dext",
                                                    app.bundlePath, driver];
        if (![NSFileManager.defaultManager fileExistsAtPath:path]) {
            return false;
        }
        // The request holds its delegate weakly.
        static MacrdpDriverRequest *delegate;
        static dispatch_once_t once;
        dispatch_once(&once, ^{ delegate = [MacrdpDriverRequest new]; });
        delegate.report = report;
        dispatch_queue_t queue = dispatch_queue_create("macrdp.security-key.install", DISPATCH_QUEUE_SERIAL);
        OSSystemExtensionRequest *request =
            [OSSystemExtensionRequest activationRequestForExtension:driver queue:queue];
        request.delegate = delegate;
        [OSSystemExtensionManager.sharedManager submitRequest:request];
        return true;
    }
}
