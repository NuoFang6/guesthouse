/* SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0 */
#import <Foundation/Foundation.h>

NS_ASSUME_NONNULL_BEGIN
// Each mixer routes just the verified machine process to its current output.
@interface GHOutputMixer : NSObject
+ (nullable instancetype)mixerForPIDFile:(NSString *)pidFile error:(NSError **)error;
@property(nonatomic, readonly) BOOL receivedSignal;
@property(nonatomic, readonly) BOOL routeCurrent;
@property(nonatomic, readonly) NSInteger level;
@property(nonatomic, readonly, getter=isMuted) BOOL muted;
- (BOOL)applyLevel:(NSInteger)level muted:(BOOL)muted error:(NSError **)error;
- (void)stop;
@end
NS_ASSUME_NONNULL_END
