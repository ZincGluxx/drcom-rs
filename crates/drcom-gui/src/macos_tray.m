#import <AppKit/AppKit.h>

// Slint owns the status item and doesn't expose its button. Only inspect our
// own windows, without relying on private window classes or changing delegates.
static BOOL markTemplate(NSView *view) {
    if ([view isKindOfClass:NSStatusBarButton.class]) {
        NSStatusBarButton *button = (NSStatusBarButton *)view;
        if (![button.toolTip hasPrefix:@"DrCom 校园网助手"] || !button.image) {
            return NO;
        }
        NSImage *mask = [button.image copy];
        mask.template = YES;
        button.image = mask;
        return button.image.isTemplate;
    }
    for (NSView *child in view.subviews) {
        if (markTemplate(child)) return YES;
    }
    return NO;
}

_Bool drcom_set_tray_template(void) {
    for (NSWindow *window in NSApp.windows) {
        if (markTemplate(window.contentView)) return 1;
    }
    return 0;
}
