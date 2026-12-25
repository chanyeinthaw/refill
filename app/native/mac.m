// The AppKit pieces Blood's ui package doesn't have: the menu bar item, native pop-up menus, a file
// picker, icon decoding, and dressing the window. Everything but refill_mac_wake runs on the main
// thread.
#import <AppKit/AppKit.h>
#import <ImageIO/ImageIO.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>

extern void *objc_autoreleasePoolPush(void);
extern void objc_autoreleasePoolPop(void *pool);

enum { ACTION_NONE, ACTION_OPEN, ACTION_QUIT };

static NSStatusItem *g_item;
static int32_t g_action;
static __weak NSWindow *g_window;
static id g_drag_monitor;

static NSString *text(const uint8_t *bytes, size_t len) {
    return [[NSString alloc] initWithBytes:bytes length:len encoding:NSUTF8StringEncoding] ?: @"";
}

// Ends the event wait the app is in, so it takes another turn. Safe from any thread.
void refill_mac_wake(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        NSEvent *e = [NSEvent otherEventWithType:NSEventTypeApplicationDefined location:NSZeroPoint modifierFlags:0
                                       timestamp:0 windowNumber:0 context:nil subtype:0 data1:0 data2:0];
        [NSApp postEvent:e atStart:NO];
    });
}

@interface RefillTray : NSObject
@end
@implementation RefillTray
- (void)open:(id)sender { (void)sender; g_action = ACTION_OPEN; refill_mac_wake(); }
- (void)quit:(id)sender { (void)sender; g_action = ACTION_QUIT; refill_mac_wake(); }
@end
static RefillTray *g_tray;

// Starts AppKit as a menu bar app (no Dock icon) and adds the menu bar item.
void refill_mac_start(void) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        g_tray = [RefillTray new];
        g_item = [NSStatusBar.systemStatusBar statusItemWithLength:NSSquareStatusItemLength];
        NSImage *icon = [NSImage imageNamed:@"tray"]
            ?: [NSImage imageWithSystemSymbolName:@"arrow.clockwise.circle" accessibilityDescription:nil];
        icon.size = NSMakeSize(18, 18);
        icon.template = YES;
        g_item.button.image = icon;
        g_item.button.toolTip = @"Refill";
        g_item.button.accessibilityLabel = @"Refill";
        NSMenu *menu = [NSMenu new];
        [menu addItemWithTitle:@"Open Refill" action:@selector(open:) keyEquivalent:@""].target = g_tray;
        [menu addItem:NSMenuItem.separatorItem];
        [menu addItemWithTitle:@"Quit Refill" action:@selector(quit:) keyEquivalent:@""].target = g_tray;
        g_item.menu = menu;
    }
}

// What was chosen in the menu bar since the last call.
int32_t refill_mac_take_action(void) {
    int32_t a = g_action;
    g_action = ACTION_NONE;
    return a;
}

// Frees what AppKit autoreleased since the last call, such as closed windows. The app's own loop never
// returns to a run loop that would. Call only between turns.
void refill_mac_drain(void) {
    static void *pool;
    if (pool) objc_autoreleasePoolPop(pool);
    pool = objc_autoreleasePoolPush();
}

void refill_mac_activate(void) {
    [NSApp activateIgnoringOtherApps:YES];
    [g_window makeKeyAndOrderFront:nil];
}

// Finishes a newly opened window: fixed size, no Dock icon, and a toolbar band of `band` points that
// drags the window except over its last `controls` points.
void refill_mac_dress(float band, float controls) {
    if (g_window) return;
    NSWindow *win = nil;
    for (NSWindow *w in NSApp.windows) {
        // A closed window can outlive its close; the ui package has taken its delegate away.
        if ((w.styleMask & NSWindowStyleMaskTitled) && w.delegate && ![w isKindOfClass:NSPanel.class]) win = w;
    }
    if (!win) return;
    g_window = win;
    [NSNotificationCenter.defaultCenter addObserverForName:NSWindowWillCloseNotification object:win queue:nil
                                                usingBlock:^(NSNotification *n) { if (n.object == g_window) g_window = nil; }];
    win.styleMask &= ~NSWindowStyleMaskResizable;
    win.collectionBehavior = NSWindowCollectionBehaviorFullScreenNone;
    // Opening the window made this a Dock app again.
    [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
    [NSApp activateIgnoringOtherApps:YES];
    if (g_drag_monitor) return;
    g_drag_monitor = [NSEvent addLocalMonitorForEventsMatchingMask:NSEventMaskLeftMouseDown handler:^NSEvent *(NSEvent *e) {
        NSWindow *w = e.window;
        if (!w || w != g_window) return e;
        NSPoint p = e.locationInWindow;
        CGFloat from_top = w.contentView.bounds.size.height - p.y;
        if (from_top > band || p.x < 80 || p.x > w.contentView.bounds.size.width - controls) return e;
        [w performWindowDragWithEvent:e];
        return nil;
    }];
}

@interface RefillChoice : NSObject
@property NSInteger chosen;
@end
@implementation RefillChoice
- (void)pick:(NSMenuItem *)item { self.chosen = item.tag; }
@end

enum { ITEM_DISABLED = 1, ITEM_DANGER = 2, ITEM_CHECKED = 4, ITEM_HEADER = 8, ITEM_SEPARATOR = 16 };

// Shows a menu hanging left of the pointer and waits. `items` is one `flags \t badge \t label` line per item;
// returns the chosen line counted from 1, or 0.
int32_t refill_mac_menu(const uint8_t *items, size_t len) {
    @autoreleasepool {
        NSMenu *menu = [NSMenu new];
        menu.autoenablesItems = NO;
        RefillChoice *choice = [RefillChoice new];
        NSInteger tag = 0;
        for (NSString *line in [text(items, len) componentsSeparatedByString:@"\n"]) {
            NSArray<NSString *> *part = [line componentsSeparatedByString:@"\t"];
            if (part.count != 3) continue;
            tag++;
            int flags = part[0].intValue;
            if (flags & ITEM_SEPARATOR) { [menu addItem:NSMenuItem.separatorItem]; continue; }
            if (flags & ITEM_HEADER) { [menu addItem:[NSMenuItem sectionHeaderWithTitle:part[2]]]; continue; }
            NSMenuItem *item = [[NSMenuItem alloc] initWithTitle:part[2] action:@selector(pick:) keyEquivalent:@""];
            item.target = choice;
            item.tag = tag;
            item.enabled = !(flags & ITEM_DISABLED);
            item.state = (flags & ITEM_CHECKED) ? NSControlStateValueOn : NSControlStateValueOff;
            if (part[1].length) item.badge = [[NSMenuItemBadge alloc] initWithString:part[1]];
            if ((flags & ITEM_DANGER) && item.enabled) {
                item.attributedTitle = [[NSAttributedString alloc] initWithString:part[2]
                    attributes:@{ NSForegroundColorAttributeName: NSColor.systemRedColor, NSFontAttributeName: [NSFont menuFontOfSize:0] }];
            }
            [menu addItem:item];
        }
        menu.appearance = [NSAppearance appearanceNamed:NSAppearanceNameAqua];
        // Top-right corner at the pointer, so menus open leftward from buttons at the window's right edge.
        NSPoint at = NSEvent.mouseLocation;
        at.x -= menu.size.width;
        [menu popUpMenuPositioningItem:nil atLocation:at inView:nil];
        return (int32_t)choice.chosen;
    }
}

// Asks for an IPA. Returns the length of the path written to `out`, or 0 when cancelled.
uint64_t refill_mac_pick_ipa(const uint8_t *title, size_t title_len, uint8_t *out, size_t cap) {
    @autoreleasepool {
        [NSApp activateIgnoringOtherApps:YES];
        NSOpenPanel *panel = [NSOpenPanel openPanel];
        panel.message = text(title, title_len);
        UTType *ipa = [UTType typeWithFilenameExtension:@"ipa"];
        if (ipa) panel.allowedContentTypes = @[ ipa ];
        if ([panel runModal] != NSModalResponseOK) return 0;
        const char *path = panel.URL.fileSystemRepresentation;
        size_t n = path ? strlen(path) : 0;
        if (n > cap) return 0;
        memcpy(out, path, n);
        return n;
    }
}

// Decodes the image at `path` into `side` x `side` straight-alpha RGBA with iOS-like rounded corners.
// Returns whether it could.
int32_t refill_mac_icon(const uint8_t *path, size_t path_len, uint32_t side, uint8_t *out, size_t cap) {
    if (cap < (size_t)side * side * 4) return 0;
    @autoreleasepool {
        NSURL *url = [NSURL fileURLWithPath:text(path, path_len)];
        CGImageSourceRef source = CGImageSourceCreateWithURL((__bridge CFURLRef)url, NULL);
        if (!source) return 0;
        CGImageRef image = CGImageSourceCreateImageAtIndex(source, 0, NULL);
        CFRelease(source);
        if (!image) return 0;
        CGColorSpaceRef srgb = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        memset(out, 0, (size_t)side * side * 4);
        CGContextRef cx = CGBitmapContextCreate(out, side, side, 8, (size_t)side * 4, srgb, (CGBitmapInfo)kCGImageAlphaPremultipliedLast);
        CGColorSpaceRelease(srgb);
        if (cx) {
            CGContextSetInterpolationQuality(cx, kCGInterpolationHigh);
            CGRect all = CGRectMake(0, 0, side, side);
            CGPathRef shape = CGPathCreateWithRoundedRect(all, side * 0.225, side * 0.225, NULL);
            CGContextAddPath(cx, shape);
            CGContextClip(cx);
            CGPathRelease(shape);
            CGContextDrawImage(cx, all, image);
            CGContextRelease(cx);
            for (size_t i = 0; i < (size_t)side * side * 4; i += 4) {
                unsigned a = out[i + 3];
                if (a == 0 || a == 255) continue;
                for (int c = 0; c < 3; c++) out[i + c] = (uint8_t)MIN(255u, out[i + c] * 255u / a);
            }
        }
        CGImageRelease(image);
        return cx != NULL;
    }
}
