module Main where

import Data.IORef (newIORef, readIORef)
import Data.List (find, unfoldr)

repeatCount :: Int
repeatCount = 10

target :: Int
target = 500

countDivisors :: Int -> Int
countDivisors n = go 1 0
  where
    go d cnt
      | d2 > n = cnt
      | n `rem` d == 0 =
          if d2 == n
            then go (d + 1) (cnt + 1)
            else go (d + 1) (cnt + 2)
      | otherwise = go (d + 1) cnt
      where
        d2 = d * d

solveOnce :: Int -> Int
solveOnce tgt =
  let triangles =
        unfoldr
          (\(acc, k) ->
            let next = acc + k
             in Just (next, (next, k + 1)))
          (0, 1)
   in case find (\t -> countDivisors t > tgt) triangles of
        Just ans -> ans
        Nothing -> 0
{-# NOINLINE solveOnce #-}

main :: IO ()
main = do
  tgtRef <- newIORef target
  let loop i lastAns total
        | i >= repeatCount = pure (lastAns, total)
        | otherwise = do
            tgt <- readIORef tgtRef
            let ans = solveOnce tgt
            ans `seq` loop (i + 1) ans (total + ans)
  (lastAns, total) <- loop 0 0 0
  putStrLn (show lastAns ++ " " ++ show total)
