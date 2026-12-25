/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1 */
#import "screen_objc.h"

@interface GHResourceCard ()
@property (nonatomic, strong) NSArray<NSTextField *> *values;
@property (nonatomic, strong) NSTextField *fpsLabel;
@property (nonatomic, strong) NSButton *closeButton;
@property (nonatomic, copy) void (^close)(void);
@property (nonatomic) NSPoint dragOffset, preferredOrigin;
@property (nonatomic) BOOL placed;
@end

@implementation GHResourceCard
static NSTextField *label(NSString *text, BOOL bold) {
    NSTextField *field = [NSTextField labelWithString:text];
    field.font = bold ? [NSFont systemFontOfSize:12 weight:NSFontWeightSemibold]
                      : [NSFont monospacedDigitSystemFontOfSize:11 weight:NSFontWeightRegular];
    field.lineBreakMode = NSLineBreakByTruncatingTail;
    field.alignment = NSTextAlignmentCenter;
    return field;
}

- (instancetype)initWithClose:(void (^)(void))close {
    self = [super initWithFrame:NSZeroRect];
    if (!self) return nil;
    self.cornerRadius = 16;
    self.close = close;
    self.hidden = YES;
    NSView *body = [[NSView alloc] initWithFrame:NSZeroRect];
    self.contentView = body;
    NSMutableArray *values = [NSMutableArray array];
    NSMutableArray *rows = [NSMutableArray arrayWithObject:@[[NSView new], label(@"Mac", YES), label(@"Guest", YES)]];
    for (NSString *name in @[@"GPU", @"CPU", @"RAM"]) {
        NSTextField *host = label(@"—", NO), *guest = label(@"—", NO);
        [values addObjectsFromArray:@[host, guest]];
        [rows addObject:@[label(name, NO), host, guest]];
    }
    _values = [values copy];
    NSGridView *grid = [NSGridView gridViewWithViews:rows];
    grid.translatesAutoresizingMaskIntoConstraints = NO;
    grid.rowSpacing = 4;
    grid.columnSpacing = 8;
    [grid columnAtIndex:0].xPlacement = NSGridCellPlacementLeading;
    [grid columnAtIndex:1].xPlacement = NSGridCellPlacementFill;
    [grid columnAtIndex:2].xPlacement = NSGridCellPlacementFill;
    [grid columnAtIndex:1].width = 104;
    [grid columnAtIndex:2].width = 104;
    [body addSubview:grid];

    _fpsLabel = label(@"", NO);
    _fpsLabel.textColor = NSColor.secondaryLabelColor;
    _fpsLabel.translatesAutoresizingMaskIntoConstraints = NO;
    [body addSubview:_fpsLabel];
    _closeButton = [NSButton buttonWithImage:[NSImage imageWithSystemSymbolName:@"xmark" accessibilityDescription:@"Close resource card"]
                                      target:self action:@selector(closeCard:)];
    _closeButton.bordered = NO;
    _closeButton.toolTip = @"Close resource card";
    _closeButton.accessibilityLabel = _closeButton.toolTip;
    _closeButton.refusesFirstResponder = YES;
    _closeButton.translatesAutoresizingMaskIntoConstraints = NO;
    [body addSubview:_closeButton];
    [NSLayoutConstraint activateConstraints:@[
        [grid.centerXAnchor constraintEqualToAnchor:body.centerXAnchor],
        [grid.topAnchor constraintEqualToAnchor:body.topAnchor constant:12],
        [_fpsLabel.centerXAnchor constraintEqualToAnchor:body.centerXAnchor],
        [_fpsLabel.topAnchor constraintEqualToAnchor:grid.bottomAnchor constant:4],
        [_closeButton.topAnchor constraintEqualToAnchor:body.topAnchor constant:8],
        [_closeButton.trailingAnchor constraintEqualToAnchor:body.trailingAnchor constant:-8],
        [_closeButton.widthAnchor constraintEqualToConstant:26],
        [_closeButton.heightAnchor constraintEqualToConstant:24],
    ]];
    return self;
}

- (void)closeCard:(id)sender { (void)sender; self.close(); }

- (void)setReadings:(NSArray<NSString *> *)values fps:(int)fps {
    for (NSUInteger i = 0; i < _values.count; i++) _values[i].stringValue = values[i];
    _fpsLabel.hidden = fps < 0;
    _fpsLabel.stringValue = fps < 0 ? @"" : [NSString stringWithFormat:@"Display · %d FPS", fps];
    [self layoutInScreen];
}

- (void)layoutInScreen {
    NSRect screen = self.superview.bounds;
    CGFloat width = MIN(320, NSWidth(screen)), height = _fpsLabel.hidden ? 92 : 113;
    NSPoint pos = _placed ? _preferredOrigin : NSMakePoint(NSMidX(screen) - width / 2, _topInset + 58);
    pos.x = MAX(NSMinX(screen), MIN(pos.x, NSMaxX(screen) - width));
    pos.y = MAX(NSMinY(screen) + _topInset, MIN(pos.y, NSMaxY(screen) - height));
    self.frame = NSMakeRect(pos.x, pos.y, width, height);
}

// Only the close button owns a click. Labels and the glass itself form one drag area.
- (NSView *)hitTest:(NSPoint)point {
    if (self.hidden || !NSPointInRect(point, self.frame)) return nil;
    NSPoint local = [_closeButton convertPoint:point fromView:self.superview];
    return NSPointInRect(local, _closeButton.bounds) ? _closeButton : self;
}

- (void)mouseDown:(NSEvent *)event {
    NSPoint p = [self.superview convertPoint:event.locationInWindow fromView:nil];
    _dragOffset = NSMakePoint(p.x - NSMinX(self.frame), p.y - NSMinY(self.frame));
}

- (void)mouseDragged:(NSEvent *)event {
    NSPoint p = [self.superview convertPoint:event.locationInWindow fromView:nil];
    _preferredOrigin = NSMakePoint(p.x - _dragOffset.x, p.y - _dragOffset.y);
    _placed = YES;
    [self layoutInScreen];
}
@end

void gh_screen_ui_set_resource_readings(GHScreenUI *ui, const char *mac_gpu, const char *guest_gpu,
                                        const char *mac_cpu, const char *guest_cpu,
                                        const char *mac_ram, const char *guest_ram, int fps) {
    if (!ui) return;
    GHScreenView *view = ui->view;
    const char *raw[] = {mac_gpu, guest_gpu, mac_cpu, guest_cpu, mac_ram, guest_ram};
    NSMutableArray *values = [NSMutableArray arrayWithCapacity:6];
    for (size_t i = 0; i < 6; i++)
        [values addObject:raw[i] ? ([NSString stringWithUTF8String:raw[i]] ?: @"—") : @"—"];
    dispatch_async(dispatch_get_main_queue(), ^{ [view.pillView setReadings:values fps:fps]; });
}
